//! How every install step reads, writes and refuses entries in ReviewQ's folders and an agent's
//! home: one set of rules for the installer and each agent's steps, with one sentence for an
//! entry ReviewQ does not own.

use std::fs::{DirBuilder, File};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use reviewq_utils::fs::{FileRefusal, FileRule, Mode, open_regular, write_atomic};
use serde::{Serialize, de::DeserializeOwned};

use crate::providers::agents::installer::InstallFailure;

/// What every file of a release must be: a regular file with one link.
pub const REGULAR: FileRule = FileRule {
    owner: false,
    private_mode: Mode::Any,
    single_link: true,
    limit: None,
};

/// A failure the person can act on, whose text says what to do, such as a conflicting entry
/// or an interrupted activation. Every other failure is internal.
#[derive(Debug)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

pub fn refused(message: impl Into<String>) -> InstallFailure {
    Box::new(Refusal(message.into()))
}

/// The refusal of an entry at `path` that ReviewQ does not own.
pub fn conflict(path: &Path) -> InstallFailure {
    refused(format!(
        "Preserved a conflicting entry at {}.",
        path.display()
    ))
}

/// The installer's answer for a file at `path` that `open_regular` refused under `REGULAR`:
/// the system's own error when it could not be opened, else "Expected a regular file at …".
pub fn refused_file(path: &Path) -> impl FnOnce(FileRefusal) -> InstallFailure + '_ {
    move |refusal| match refusal {
        FileRefusal::Missing => io::Error::from(rustix::io::Errno::NOENT).into(),
        FileRefusal::Io(error) => error.into(),
        _ => format!("Expected a regular file at {}.", path.display()).into(),
    }
}

/// Makes each missing folder of `path` owner-only under a parent the user owns, then checks
/// that `path` is the user's folder, and owner-only when `owner_only`.
pub fn ensure_dir(path: &Path, owner_only: bool) -> Result<(), InstallFailure> {
    absolute(path)?;
    let user = rustix::process::getuid().as_raw();
    let mut current = PathBuf::from("/");
    for name in path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    }) {
        current.push(name);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(conflict(&current)),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if parent(&current)?.metadata()?.uid() != user {
                    return Err(conflict(&current));
                }
                match DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => sync(parent(&current)?)?,
                    Err(error)
                        if error.kind() == ErrorKind::AlreadyExists
                            && current.symlink_metadata().is_ok_and(|meta| meta.is_dir()) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    let info = path.symlink_metadata()?;
    if !info.is_dir() || info.uid() != user || (owner_only && info.mode() & 0o777 != 0o700) {
        return Err(conflict(path));
    }
    Ok(())
}

/// Refuses a path that is not absolute or that climbs with `..`.
pub fn absolute(path: &Path) -> Result<(), InstallFailure> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("Expected a canonical absolute path at {}.", path.display()).into());
    }
    Ok(())
}

pub fn parent(path: &Path) -> Result<&Path, InstallFailure> {
    path.parent().ok_or_else(|| conflict(path))
}

pub fn sync(path: &Path) -> Result<(), InstallFailure> {
    File::open(path)?.sync_all()?;
    Ok(())
}

/// The owner-only JSON file at `path`, at most 4 MiB; `None` when there is none.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, InstallFailure> {
    read_json_with_limit(path, 4 * 1024 * 1024)
}

pub fn read_json_with_limit<T: DeserializeOwned>(
    path: &Path,
    limit: u64,
) -> Result<Option<T>, InstallFailure> {
    if !exists(path)? {
        return Ok(None);
    }
    let (file, _) = open_regular(path, &REGULAR).map_err(refused_file(path))?;
    private(&file, path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(conflict(path));
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Replaces `path` with `value` as compact JSON and a newline, in one atomic write.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), InstallFailure> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(write_atomic(path, &bytes, exists(path)?)?)
}

/// Refuses `file`, opened at `path`, unless it is the user's own regular file with one link
/// and mode 0600.
pub fn private(file: &File, path: &Path) -> Result<(), InstallFailure> {
    let info = file.metadata()?;
    if !info.is_file()
        || info.nlink() != 1
        || info.mode() & 0o777 != 0o600
        || info.uid() != rustix::process::getuid().as_raw()
    {
        return Err(conflict(path));
    }
    Ok(())
}

/// Whether anything, a link included, is at `path`.
pub fn exists(path: &Path) -> Result<bool, InstallFailure> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
