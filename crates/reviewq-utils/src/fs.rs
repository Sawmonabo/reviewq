//! Paths and files: a checked absolute path, opening a regular file under a rule, atomic
//! writes, owner-only folders, private temporary and scratch files, and the disk-backed check.

use std::fmt;
use std::fs::{DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use rustix::fs::OFlags;

/// A local path resolved to its canonical absolute form by a trusted caller.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct AbsolutePath(PathBuf);

impl AbsolutePath {
    /// Checks path structure. The caller proves filesystem identity.
    pub fn from_canonical(path: PathBuf) -> Result<Self, NotAbsolute> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(NotAbsolute);
        }
        Ok(Self(path))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl fmt::Debug for AbsolutePath {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str("AbsolutePath(<private>)")
    }
}

/// A path that is not absolute or holds "..".
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("The path must be absolute, with no \"..\" in it.")]
pub struct NotAbsolute;

/// Why `create_private_dirs` made no folder at a path.
#[derive(Debug)]
pub enum DirRefusal {
    /// An entry on the way is not a real folder.
    NotDirectory(PathBuf),
    /// A missing folder's parent belongs to another user.
    UnownedParent(PathBuf),
    Io(io::Error),
}

/// What a regular file must be to be read.
#[derive(Clone, Copy, Debug)]
pub struct FileRule {
    /// Owned by the user running ReviewQ.
    pub owner: bool,
    pub private_mode: Mode,
    /// One link only, so no other name reaches it.
    pub single_link: bool,
    /// At most this many bytes.
    pub limit: Option<u64>,
}

/// The permission bits a file may have.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Any,
    NoGroupOrOther,
    /// Exactly these bits of `0o777`.
    Exactly(u32),
}

/// Why a file was not opened or read under a `FileRule`.
#[derive(Debug)]
pub enum FileRefusal {
    Missing,
    NotRegular,
    NotOwned,
    OpenToOthers,
    Linked,
    TooLarge,
    Io(io::Error),
}

/// An unnamed file in `directory` that only its owner may read, gone once closed.
pub fn temp_file_in(directory: &Path) -> io::Result<File> {
    let file = tempfile::tempfile_in(directory)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Whether the open `file` is on a disk-backed file system ReviewQ admits for large
/// disposable files.
pub fn on_disk(file: &File) -> io::Result<bool> {
    Ok(admits_disk_scratch(
        rustix::fs::fstatfs(file)?.f_type as u64,
    ))
}

/// A `temp_file_in` file in `directory`, or `None` unless the folder and then the open file
/// are `on_disk`.
pub fn scratch_file_in(directory: &Path) -> io::Result<Option<File>> {
    if !admits_disk_scratch(rustix::fs::statfs(directory)?.f_type as u64) {
        return Ok(None);
    }
    let file = temp_file_in(directory)?;
    // The open file is checked too, in case its folder moved meanwhile.
    Ok(on_disk(&file)?.then_some(file))
}

/// Makes each missing folder of the absolute `path`, from `/` down, with mode 0700 under a
/// parent the user owns, syncing the parent after each. A folder another process makes at the
/// same moment is accepted. The caller checks `path` itself before and after.
pub fn create_private_dirs(path: &Path) -> Result<(), DirRefusal> {
    let user = rustix::process::getuid().as_raw();
    let mut current = PathBuf::from("/");
    for name in path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    }) {
        current.push(name);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(DirRefusal::NotDirectory(current)),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // `current` ends in a name, so it always has a parent.
                let parent = current.parent().unwrap_or(Path::new("/"));
                if parent.metadata().map_err(DirRefusal::Io)?.uid() != user {
                    return Err(DirRefusal::UnownedParent(current));
                }
                match DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => File::open(parent)
                        .and_then(|folder| folder.sync_all())
                        .map_err(DirRefusal::Io)?,
                    Err(error)
                        if error.kind() == ErrorKind::AlreadyExists
                            && current.symlink_metadata().is_ok_and(|meta| meta.is_dir()) => {}
                    Err(error) => return Err(DirRefusal::Io(error)),
                }
            }
            Err(error) => return Err(DirRefusal::Io(error)),
        }
    }
    Ok(())
}

/// Opens `path` for reading without following a symbolic link and without blocking on a
/// special file, then checks it under `rule`.
pub fn open_regular(path: &Path, rule: &FileRule) -> Result<(File, Metadata), FileRefusal> {
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => FileRefusal::Missing,
            _ => FileRefusal::Io(error),
        })?;
    let metadata = check(&file, rule)?;
    Ok((file, metadata))
}

/// The checks of `open_regular`, on a file the caller already opened.
pub fn check(file: &File, rule: &FileRule) -> Result<Metadata, FileRefusal> {
    let metadata = file.metadata().map_err(FileRefusal::Io)?;
    if !metadata.is_file() {
        return Err(FileRefusal::NotRegular);
    }
    if rule.owner && metadata.uid() != rustix::process::getuid().as_raw() {
        return Err(FileRefusal::NotOwned);
    }
    let open_to_others = match rule.private_mode {
        Mode::Any => false,
        Mode::NoGroupOrOther => metadata.mode() & 0o077 != 0,
        Mode::Exactly(bits) => metadata.mode() & 0o777 != bits,
    };
    if open_to_others {
        return Err(FileRefusal::OpenToOthers);
    }
    if rule.single_link && metadata.nlink() != 1 {
        return Err(FileRefusal::Linked);
    }
    if rule.limit.is_some_and(|limit| metadata.len() > limit) {
        return Err(FileRefusal::TooLarge);
    }
    Ok(metadata)
}

/// The bytes of the file at `path`, opened and checked as `open_regular` does. A file that
/// grows past the rule's limit while it is read is refused as `TooLarge`.
pub fn read_regular(path: &Path, rule: &FileRule) -> Result<(Vec<u8>, Metadata), FileRefusal> {
    let (file, metadata) = open_regular(path, rule)?;
    let mut bytes = Vec::new();
    match rule.limit {
        Some(limit) => {
            file.take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(FileRefusal::Io)?;
            if bytes.len() as u64 > limit {
                return Err(FileRefusal::TooLarge);
            }
        }
        None => {
            (&file).read_to_end(&mut bytes).map_err(FileRefusal::Io)?;
        }
    }
    Ok((bytes, metadata))
}

/// Writes `bytes` to `path` in one step: a `.reviewq-write.` stage of mode 0600 in the same
/// folder, synced, then renamed over `path` when `replace`, or only where nothing is there,
/// then the folder synced.
pub fn write_atomic(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let directory = path.parent().ok_or(ErrorKind::InvalidInput)?;
    let mut stage = tempfile::Builder::new()
        .prefix(".reviewq-write.")
        .permissions(Permissions::from_mode(0o600))
        .tempfile_in(directory)?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    let persisted = if replace {
        stage.persist(path)
    } else {
        stage.persist_noclobber(path)
    };
    // The text keeps tempfile's "failed to persist temporary file: …".
    persisted.map_err(|error| io::Error::new(error.error.kind(), error.to_string()))?;
    File::open(directory)?.sync_all()
}

/// Linux file system types admitted for large disposable disk-backed files: ext, XFS, Btrfs,
/// F2FS and ZFS.
fn admits_disk_scratch(filesystem: u64) -> bool {
    matches!(
        filesystem,
        0xef53 | 0x5846_5342 | 0x9123_683e | 0xf2f5_2010 | 0x2fc1_2fc1
    )
}
