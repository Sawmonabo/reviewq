//! Finding the file that holds a session's transcript under the agent's home, and proving
//! from its opening rows that it is the session's.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use reviewq_protocol::ids::AgentSessionId;
use rustix::fs::{self as secure, Mode, OFlags, ResolveFlags};
use sha2::{Digest, Sha256};

use super::reader::{input, next_line};
use crate::Error;
use crate::providers::agents::identity::AgentBinding;
use crate::providers::agents::transcript::TranscriptFormat;
use crate::transcripts::session::{TranscriptParent, TranscriptSession};

/// The most folder entries one search for a transcript file visits.
pub const MAX_DISCOVERY_ENTRIES: usize = 16_384;
/// The most bytes read from the opening rows of one candidate file.
pub const IDENTITY_SCAN_BYTES: u64 = 64 * 1024 * 1024;

/// A transcript file proven to be one session's, open for reading.
pub struct FileSource {
    pub file: File,
    pub format: &'static dyn TranscriptFormat,
    pub session_id: AgentSessionId,
    pub fingerprint: [u8; 32],
    pub root_session: Option<AgentSessionId>,
    pub path: PathBuf,
}

/// The identity fields of one opening row of a transcript file.
#[derive(Default)]
pub struct IdentityRecord {
    pub session: Option<String>,
    pub cwd: Option<PathBuf>,
    pub parent: Option<String>,
    pub agent: Option<String>,
    pub sidechain: bool,
}

/// What the opening rows of a candidate file show of the conversation a binding names.
pub enum Check {
    /// A row proves the binding.
    Proven(FileSource),
    /// No file, or one read to its end whose rows name no folder and no other conversation:
    /// the host has not written the conversation there.
    Unwritten,
    /// A written file that does not prove the binding: a row of another conversation or
    /// folder, a row that cannot be read, or more rows than are read here.
    Other,
}

/// What `open_under` opens: a file, which it opens without waiting on a pipe, or a folder.
#[derive(Clone, Copy)]
pub enum OpenKind {
    File,
    Directory,
}

/// The session's transcript file: the stored path when its rows prove the session, or the one
/// found by walking the agent's layout when no path is stored.
pub fn open(
    format: &'static dyn TranscriptFormat,
    session: &TranscriptSession,
    cancelled: &AtomicBool,
) -> Result<Option<FileSource>, Error> {
    let (binding, parent) = (&session.binding, session.parent.as_ref());
    let Some(path) = &session.source else {
        return discover(format, binding, parent, cancelled);
    };
    verify(format, binding, parent, path.as_path(), cancelled)?
        .ok_or(Error::NotFound)
        .map(Some)
}

/// The file found by walking the agent's layout for the binding's session.
pub fn discover(
    format: &'static dyn TranscriptFormat,
    binding: &AgentBinding,
    child: Option<&TranscriptParent>,
    cancelled: &AtomicBool,
) -> Result<Option<FileSource>, Error> {
    if !format.discovers(child) {
        return Ok(None);
    }
    let identity = binding.identity();
    let home = identity.agent_home().as_path();
    let session = identity.agent_session_id().as_str();
    let layout = format.layout();
    let mut budget = MAX_DISCOVERY_ENTRIES;
    let mut match_source = None;
    for folder in layout.folders {
        visit(
            &home.join(folder),
            layout.depth,
            &mut budget,
            cancelled,
            &mut |path| {
                let name = path
                    .file_name()
                    .and_then(|part| part.to_str())
                    .unwrap_or_default();
                if format.names_session(name, session)
                    && let Some(source) = verify(format, binding, child, path, cancelled)?
                {
                    if match_source.is_some() {
                        return Err(Error::Conflict);
                    }
                    match_source = Some(source);
                }
                Ok(())
            },
        )?;
    }
    Ok(match_source)
}

/// The file at `candidate` when its opening rows prove the binding.
pub fn verify(
    format: &'static dyn TranscriptFormat,
    binding: &AgentBinding,
    parent: Option<&TranscriptParent>,
    candidate: &Path,
    cancelled: &AtomicBool,
) -> Result<Option<FileSource>, Error> {
    Ok(
        match check(format, binding, parent, candidate, cancelled)? {
            Check::Proven(source) => Some(source),
            Check::Unwritten | Check::Other => None,
        },
    )
}

/// What the opening rows of the file at `candidate` show of the binding's session.
pub fn check(
    format: &'static dyn TranscriptFormat,
    binding: &AgentBinding,
    parent: Option<&TranscriptParent>,
    candidate: &Path,
    cancelled: &AtomicBool,
) -> Result<Check, Error> {
    let identity = binding.identity();
    let root = identity.agent_home().as_path();
    let rel = candidate.strip_prefix(root).map_err(|_| Error::Forbidden)?;
    let mut components = rel.components();
    let first = components.next();
    let layout = format.layout();
    let expected_folder = matches!(
        first,
        Some(Component::Normal(name)) if layout.folders.iter().any(|folder| name == *folder)
    );
    if !expected_folder
        || !components
            .clone()
            .all(|part| matches!(part, Component::Normal(_)))
        || !format.path_fits(
            candidate,
            components.count(),
            identity.agent_session_id().as_str(),
            parent,
        )
    {
        return Err(Error::Forbidden);
    }
    let Some(file) = source_file(root, rel)? else {
        return Ok(Check::Unwritten);
    };
    let metadata = file.metadata().map_err(fs_error)?;
    let mut written = false;
    let mut budget = IDENTITY_SCAN_BYTES;
    let mut offset = 0;
    for _ in 0..layout.opening_rows {
        if offset == metadata.len() {
            break;
        }
        let end = next_line(&file, offset, metadata.len(), &mut budget, cancelled)?;
        let record = format.read_identity(&mut input(&file, offset, end, cancelled));
        if let Ok(record) = &record
            && format.identity_matches(record, binding, parent)
        {
            let mut sample = Vec::new();
            input(&file, offset, end, cancelled)
                .take(4096)
                .read_to_end(&mut sample)
                .map_err(fs_error)?;
            let mut fingerprint = Sha256::new();
            fingerprint.update(candidate.as_os_str().as_encoded_bytes());
            fingerprint.update(offset.to_be_bytes());
            fingerprint.update(end.to_be_bytes());
            fingerprint.update(sample);
            return Ok(Check::Proven(FileSource {
                file,
                format,
                session_id: identity.agent_session_id().clone(),
                fingerprint: fingerprint.finalize().into(),
                root_session: format.root_session(parent),
                path: candidate.to_path_buf(),
            }));
        }
        // A host's opening rows name only the conversation. One naming a folder or another
        // conversation shows this file is written and is not the binding's, and so does one
        // that cannot be read, unless it is the last and may still be being written.
        written |= match record {
            Ok(record) => {
                let other = |session: String| session != identity.agent_session_id().as_str();
                record.cwd.is_some() || record.session.is_some_and(other)
            }
            Err(_) => end < metadata.len(),
        };
        offset = end;
    }
    Ok(if written || offset < metadata.len() {
        Check::Other
    } else {
        Check::Unwritten
    })
}

/// Opens `rel` beneath `root` without following a link, when both are the user's own.
pub fn source_file(root: &Path, rel: &Path) -> Result<Option<File>, Error> {
    let root = open_root(root).map_err(fs_error)?;
    let Some(file) = open_under(&root, rel, OpenKind::File).map_err(fs_error)? else {
        return Ok(None);
    };
    let owner = rustix::process::getuid().as_raw();
    let metadata = file.metadata().map_err(fs_error)?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || root.metadata().map_err(fs_error)?.uid() != owner
    {
        return Err(Error::Forbidden);
    }
    Ok(Some(file))
}

/// Whether the folder a transcript row names is the binding's, as written or once resolved.
pub fn same_cwd(record: &IdentityRecord, binding: &AgentBinding) -> bool {
    record.cwd.as_deref().is_some_and(|path| {
        path == binding.cwd().as_path()
            || path.canonicalize().ok().as_deref() == Some(binding.cwd().as_path())
    })
}

/// The error of a failed file read, as the transcript reports it.
pub fn fs_error(error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(18 | 40) => Error::Forbidden,
        _ => match error.kind() {
            io::ErrorKind::NotFound => Error::NotFound,
            io::ErrorKind::PermissionDenied => Error::Forbidden,
            _ => Error::Unavailable,
        },
    }
}

/// Opens the folder at `path` without following a link on the way.
pub fn open_root(path: &Path) -> io::Result<File> {
    secure::openat2(
        secure::CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .map(File::from)
    .map_err(io::Error::from)
}

/// Opens the file or folder at `relative` beneath the open folder `root` without leaving it or
/// following a link, and a file without waiting on a pipe; `None` when nothing is there.
pub fn open_under(root: &File, relative: &Path, kind: OpenKind) -> io::Result<Option<File>> {
    let kind = match kind {
        OpenKind::File => OFlags::NONBLOCK,
        OpenKind::Directory => OFlags::DIRECTORY,
    };
    match secure::openat2(
        root,
        relative,
        OFlags::RDONLY | OFlags::CLOEXEC | kind,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn visit(
    path: &Path,
    depth: usize,
    budget: &mut usize,
    cancelled: &AtomicBool,
    observe: &mut impl FnMut(&Path) -> Result<(), Error>,
) -> Result<(), Error> {
    let directory = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map_err(fs_error)?,
        Ok(_) => return Err(Error::Forbidden),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(fs_error(error)),
    };
    for item in directory {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        *budget = budget.checked_sub(1).ok_or(Error::SessionFolderTooLarge)?;
        let item = item.map_err(fs_error)?;
        let class = item.file_type().map_err(fs_error)?;
        if depth > 0 && class.is_dir() {
            visit(&item.path(), depth - 1, budget, cancelled, observe)?;
        } else if class.is_file() {
            observe(&item.path())?;
        }
    }
    Ok(())
}
