//! The data directory: its exclusive lock, the files beside the database, and owner-marked
//! staging folders for setup and verification copies.

use std::ffi::{OsStr, OsString};
use std::fs::{self as std_fs, File, Metadata, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use reviewq_utils::fs::AbsolutePath;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use rustix::process::geteuid;
use tempfile::{Builder, TempDir};

use crate::Error;

const STAGE_PREFIX: &str = ".reviewq-stage-";
const STAGE_MARKER: &str = "owner";
const STAGE_MARKER_HEADER: &[u8] = b"reviewq-sqlite-stage-v1\0";
const STAGE_DATABASE: &str = "reviewq.sqlite3";
const STAGE_WAL: &str = "reviewq.sqlite3-wal";
/// The only names a staging folder may hold besides its marker.
const STAGE_FILES: [&str; 4] = [
    STAGE_DATABASE,
    STAGE_WAL,
    "reviewq.sqlite3-shm",
    "reviewq.sqlite3-journal",
];

/// The private folder that holds the database, its SQLite files, the side caches and the
/// staging folders.
pub(crate) struct DataDir {
    directory: File,
    path: PathBuf,
    name: OsString,
}

impl DataDir {
    pub(crate) fn resolve(path: &AbsolutePath) -> Result<Self, Error> {
        let path = path.as_path();
        let parent = path
            .parent()
            .ok_or_else(|| Error::path(path, "expected an existing private data directory"))?;
        let name = path
            .file_name()
            .ok_or_else(|| Error::path(path, "expected a database filename"))?;
        let directory = open_parent(parent)?;
        let meta = directory.metadata()?;
        if meta.uid() != geteuid().as_raw() || meta.mode() & 0o7777 != 0o700 {
            return Err(Error::path(
                parent,
                "data directory must be owned by the current user with mode 0700",
            ));
        }
        require_local_filesystem(&directory, parent)?;
        Ok(Self {
            directory,
            path: path.into(),
            name: name.into(),
        })
    }

    pub(crate) fn try_lock(&self) -> Result<(), Error> {
        if self.try_hold()? {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }

    /// Takes the data directory's exclusive lock, or returns `false` when another holder has it.
    pub(crate) fn try_hold(&self) -> Result<bool, Error> {
        match self.directory.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// The database file's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn file(&self, suffix: &str) -> Result<Option<File>, Error> {
        let mut name = self.name.clone();
        name.push(suffix);
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let opened = match fs::openat(&self.directory, &name, flags, Mode::empty()) {
            Ok(descriptor) => File::from(descriptor),
            Err(Errno::NOENT) => return Ok(None),
            Err(Errno::LOOP) => {
                return Err(Error::path(
                    &self.parent().join(&name),
                    "symbolic links are unsupported",
                ));
            }
            Err(error) => return Err(error.into()),
        };
        let meta = opened.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != geteuid().as_raw()
            || meta.mode() & 0o7777 != 0o600
        {
            return Err(Error::path(
                &self.parent().join(&name),
                "expected a regular, singly linked file owned by the current user with mode 0600",
            ));
        }
        Ok(Some(opened))
    }

    /// Puts a staged database at the database's name, which must be free.
    pub(crate) fn publish(&self, staged: &Path) -> Result<(), Error> {
        fs::renameat_with(
            fs::CWD,
            staged,
            &self.directory,
            &self.name,
            RenameFlags::NOREPLACE,
        )?;
        self.directory.sync_all()?;
        Ok(())
    }

    /// Puts a staged file at a sibling name, replacing whatever file is there. The suffix
    /// must be non-empty, so the database itself can never be replaced this way.
    pub(crate) fn replace_sibling(&self, staged: &Path, suffix: &str) -> Result<(), Error> {
        let destination = self.sibling(suffix)?;
        fs::renameat_with(
            fs::CWD,
            staged,
            &self.directory,
            &destination,
            RenameFlags::empty(),
        )?;
        self.directory.sync_all()?;
        Ok(())
    }

    /// Removes a sibling file if present, without following a symbolic link. The suffix must
    /// be non-empty, so the database itself can never be removed this way.
    pub(crate) fn remove_sibling(&self, suffix: &str) -> Result<(), Error> {
        match fs::unlinkat(&self.directory, &self.sibling(suffix)?, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// A new owner-marked staging folder beside the database.
    pub(crate) fn stage(&self) -> Result<Stage, Error> {
        let root = Builder::new()
            .prefix(STAGE_PREFIX)
            .permissions(std_fs::Permissions::from_mode(0o700))
            .tempdir_in(self.parent())?;
        let root_metadata = std_fs::symlink_metadata(root.path())?;
        let mut file = create_private(&root.path().join(STAGE_MARKER))?;
        file.write_all(&stage_marker(&root_metadata, &self.directory.metadata()?))?;
        file.sync_all()?;
        File::open(root.path())?.sync_all()?;
        let database = root.path().join(STAGE_DATABASE);
        Ok(Stage { root, database })
    }

    /// Removes the staging folders this data directory's stores left. Requires the exclusive
    /// lock and leaves unrecognized entries intact.
    pub(crate) fn reclaim_stages(&self) -> Result<(), Error> {
        let parent = self.directory.metadata()?;
        for item in std_fs::read_dir(self.parent())? {
            let item = item?;
            if !item
                .file_name()
                .as_encoded_bytes()
                .starts_with(STAGE_PREFIX.as_bytes())
                || !item.file_type()?.is_dir()
            {
                continue;
            }
            let path = item.path();
            let metadata = item.metadata()?;
            if metadata.uid() != geteuid().as_raw() || metadata.mode() & 0o7777 != 0o700 {
                continue;
            }
            if !recognized_stage(&path, &stage_marker(&metadata, &parent))? {
                continue;
            }
            std_fs::remove_dir_all(path)?;
        }
        Ok(())
    }

    fn parent(&self) -> &Path {
        self.path.parent().expect("validated data directory parent")
    }

    fn sibling(&self, suffix: &str) -> Result<OsString, Error> {
        if suffix.is_empty() {
            return Err(Error::path(
                &self.path,
                "expected a sibling of the database",
            ));
        }
        let mut name = self.name.clone();
        name.push(suffix);
        Ok(name)
    }
}

/// A staging folder, removed with everything in it when dropped.
pub(crate) struct Stage {
    root: TempDir,
    pub(crate) database: PathBuf,
}

impl Stage {
    pub(crate) fn wal(&self) -> PathBuf {
        self.root.path().join(STAGE_WAL)
    }
}

/// Creates a new owner-only file, failing when the name is taken.
pub(crate) fn create_private(path: &Path) -> Result<File, Error> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

fn open_parent(parent: &Path) -> Result<File, Error> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = File::from(fs::open("/", flags, Mode::empty())?);
    let mut visited = PathBuf::from("/");
    for component in parent.components() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => {
                return Err(Error::path(parent, "expected a canonical absolute path"));
            }
        };
        visited.push(name);
        directory = open_child(&directory, name, &visited, flags)?;
        if !trusted_directory(&directory.metadata()?) {
            return Err(Error::path(
                &visited,
                "unsafe parent directory ownership or permissions",
            ));
        }
    }
    Ok(directory)
}

fn open_child(directory: &File, name: &OsStr, path: &Path, flags: OFlags) -> Result<File, Error> {
    match fs::openat(directory, name, flags, Mode::empty()) {
        Ok(descriptor) => Ok(File::from(descriptor)),
        Err(Errno::NOTDIR | Errno::LOOP) => Err(Error::path(
            path,
            "expected a real directory without symlinks",
        )),
        Err(error) => Err(error.into()),
    }
}

fn trusted_directory(meta: &Metadata) -> bool {
    let owner = meta.uid();
    let mode = meta.mode();
    (owner == 0 || owner == geteuid().as_raw())
        && (mode & 0o022 == 0 || owner == 0 && mode & 0o1000 != 0)
}

fn require_local_filesystem(directory: &File, path: &Path) -> Result<(), Error> {
    let stat = fs::fstatfs(directory)?;
    // Linux NFS, SMB/CIFS, 9P, AFS, Ceph, CODA, and NCP filesystem signatures.
    if matches!(
        stat.f_type as u32,
        0x6969
            | 0x517b
            | 0xff53_4d42
            | 0xfe53_4d42
            | 0x0102_1997
            | 0x5346_414f
            | 0x00c3_6400
            | 0x7375_7245
            | 0x564c
    ) {
        return Err(Error::path(path, "SQLite WAL requires local storage"));
    }
    Ok(())
}

fn stage_marker(stage: &Metadata, parent: &Metadata) -> Vec<u8> {
    let mut data = STAGE_MARKER_HEADER.to_vec();
    for value in [parent.dev(), parent.ino(), stage.dev(), stage.ino()] {
        data.extend_from_slice(&value.to_be_bytes());
    }
    data
}

fn recognized_stage(path: &Path, expected: &[u8]) -> Result<bool, Error> {
    let mut has_marker = false;
    for item in std_fs::read_dir(path)? {
        let item = item?;
        let name = item.file_name();
        if name != STAGE_MARKER && !STAGE_FILES.iter().any(|file| name == *file) {
            return Ok(false);
        }
        if !item.file_type()?.is_file() {
            return Ok(false);
        }
        let metadata = item.metadata()?;
        if metadata.uid() != geteuid().as_raw()
            || metadata.mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
        {
            return Ok(false);
        }
        if name == STAGE_MARKER {
            let mut bytes = Vec::new();
            File::open(item.path())?
                .take(expected.len() as u64 + 1)
                .read_to_end(&mut bytes)?;
            has_marker = bytes == expected;
        }
    }
    Ok(has_marker)
}
