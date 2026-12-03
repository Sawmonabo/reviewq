//! Compare and atomically replace a file in the Codex home without losing concurrent edits.

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use rustix::fs::{CWD, OFlags, RenameFlags, renameat_with};

use reviewq_core::providers::agents::installer::InstallFailure;

/// The largest file in the Codex home ReviewQ reads.
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
/// How many times `replace` reads, computes and stages again after another writer changed the
/// config during its rename.
const ATTEMPTS: usize = 5;

/// A file's bytes and permission bits.
#[derive(Clone)]
pub(super) struct Existing {
    pub(crate) bytes: Vec<u8>,
    pub(crate) mode: u32,
}

/// What `replace` did with a config file in the Codex home.
pub(super) enum Replacement {
    /// The Codex home is missing.
    Missing,
    /// The computation asked for no change.
    Unchanged,
    /// The config was replaced. `verified` is whether it still read as the replacement
    /// afterwards; a failed check leaves the replacement in place.
    Replaced {
        verified: Result<(), InstallFailure>,
    },
}

/// The file at `path`: `None` when there is none. Fails for anything but a regular file the
/// user owns, with one link, reached without a symbolic link and within `FILE_LIMIT`.
pub(super) fn read(path: &Path) -> Result<Option<Existing>, InstallFailure> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != rustix::process::getuid().as_raw()
        || metadata.nlink() != 1
        || path.canonicalize()? != path
    {
        return Err(format!(
            "Expected an owned regular Codex file at {}.",
            path.display()
        )
        .into());
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(format!("{} is larger than ReviewQ reads.", path.display()).into());
    }
    Ok(Some(Existing {
        bytes,
        mode: metadata.mode() & 0o777,
    }))
}

/// Replaces `config` with what `compute` makes of its current contents: `None` for no change,
/// or the new contents (`None` to remove the file). The replacement is written and synced in a
/// private directory beside the config first, because a sync can take seconds on a busy disk,
/// and then swapped in only while the config still reads as it did when `compute` saw it.
/// ReviewQ's install lock already serializes its own edits; when an editor changed the config
/// in between, or during the swap, its change is kept and the config is read, computed and
/// staged again, up to `ATTEMPTS` times.
pub(super) fn replace(
    config: &Path,
    mut compute: impl FnMut(Option<&Existing>) -> Result<Option<Option<Existing>>, InstallFailure>,
) -> Result<Replacement, InstallFailure> {
    for _ in 0..ATTEMPTS {
        let before = read(config)?;
        let Some(after) = compute(before.as_ref())? else {
            return Ok(Replacement::Unchanged);
        };
        let Some(parent) = home_directory(config)? else {
            return Ok(Replacement::Missing);
        };
        let stage = staging_directory(parent)?;
        if let Some(after) = &after {
            stage_file(&stage.path().join("config"), &after.bytes, after.mode)?;
        }
        if !same(read(config)?.as_ref(), before.as_ref())
            || !publish(config, stage, before.as_ref(), after.as_ref())?
        {
            continue;
        }
        let verified = if same(read(config)?.as_ref(), after.as_ref()) {
            Ok(())
        } else {
            Err(changed())
        };
        return Ok(Replacement::Replaced { verified });
    }
    Err(changed())
}

/// The directory that holds `config`, after checking that the current user owns it and that
/// it is reached without a symbolic link. `None` when it is missing.
fn home_directory(config: &Path) -> Result<Option<&Path>, InstallFailure> {
    let parent = parent(config)?;
    let metadata = match parent.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::getuid().as_raw()
        || parent.canonicalize()? != parent
    {
        return Err("Expected an owned Codex profile directory.".into());
    }
    Ok(Some(parent))
}

pub(super) fn sync_parent(config: &Path) -> Result<(), InstallFailure> {
    Ok(File::open(parent(config)?)?.sync_all()?)
}

/// Replaces `config` with the file staged in `stage`, or removes it when `after` is `None`.
/// `false`, with the config as another writer left it, when that writer changed it during the
/// swap.
fn publish(
    config: &Path,
    mut stage: tempfile::TempDir,
    before: Option<&Existing>,
    after: Option<&Existing>,
) -> Result<bool, InstallFailure> {
    let candidate = stage.path().join("config");
    let Some(before) = before else {
        return match rename(&candidate, config, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(rustix::io::Errno::EXIST) => Ok(false),
            Err(error) => Err(error.into()),
        };
    };
    let staged_identity = after.map(|_| candidate.symlink_metadata()).transpose()?;
    // An editor ignores ReviewQ's lock. Keep whatever the swap displaces until its actual
    // bytes and mode have been checked.
    stage.disable_cleanup(true);
    let committed = if after.is_some() {
        rename(&candidate, config, RenameFlags::EXCHANGE)
    } else {
        rename(config, &candidate, RenameFlags::NOREPLACE)
    };
    if let Err(error) = committed {
        stage.disable_cleanup(false);
        return Err(error.into());
    }
    let displaced = read(&candidate);
    if displaced
        .as_ref()
        .is_ok_and(|actual| same(actual.as_ref(), Some(before)))
    {
        stage.disable_cleanup(false);
        return Ok(true);
    }
    let restored = displaced.ok().flatten().is_some_and(|displaced| {
        restore_displaced(
            config,
            &candidate,
            &displaced,
            after.zip(staged_identity.as_ref()),
        )
        .is_ok()
    });
    if restored {
        stage.disable_cleanup(false);
        return Ok(false);
    }
    Err(format!(
        "Concurrent Codex settings writes prevented recovery. Displaced data was saved under {}.",
        stage.keep().display()
    )
    .into())
}

/// Puts back the file an editor wrote while ReviewQ swapped `config`.
fn restore_displaced(
    config: &Path,
    candidate: &Path,
    displaced: &Existing,
    replacement: Option<(&Existing, &Metadata)>,
) -> Result<(), InstallFailure> {
    let original = candidate.symlink_metadata()?;
    // Keep the raced bytes even if another editor replaces the restored file before it can
    // be verified.
    stage_file(
        &candidate.with_file_name("displaced"),
        &displaced.bytes,
        0o600,
    )?;
    if let Some((replacement, identity)) = replacement {
        if !is_candidate(config, identity, replacement) {
            return Err(changed());
        }
        rename(candidate, config, RenameFlags::EXCHANGE)?;
        if !is_candidate(candidate, identity, replacement) {
            return Err(changed());
        }
    } else {
        rename(candidate, config, RenameFlags::NOREPLACE)?;
    }
    if !is_candidate(config, &original, displaced) {
        return Err(changed());
    }
    Ok(())
}

fn changed() -> InstallFailure {
    "Codex changed its profile config during setup.".into()
}

fn same(left: Option<&Existing>, right: Option<&Existing>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.mode == right.mode && left.bytes == right.bytes,
        (None, None) => true,
        _ => false,
    }
}

fn parent(path: &Path) -> Result<&Path, InstallFailure> {
    path.parent()
        .ok_or("Missing Codex profile directory.".into())
}

fn rename(from: &Path, to: &Path, flags: RenameFlags) -> Result<(), rustix::io::Errno> {
    renameat_with(CWD, from, CWD, to, flags)
}

fn staging_directory(parent: &Path) -> Result<tempfile::TempDir, InstallFailure> {
    Ok(tempfile::Builder::new()
        .prefix(".reviewq-config-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}

fn stage_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), InstallFailure> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    Ok(file.sync_all()?)
}

fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

fn is_candidate(path: &Path, original: &Metadata, contents: &Existing) -> bool {
    path.symlink_metadata()
        .is_ok_and(|current| identity(original) == identity(&current))
        && read(path).is_ok_and(|current| same(current.as_ref(), Some(contents)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn an_editor_write_during_the_swap_is_restored() -> Result<(), InstallFailure> {
        let home = tempfile::tempdir()?;
        let directory = home.path().canonicalize()?;
        let config = directory.join("hooks.json");
        let before = Existing {
            bytes: b"{}".to_vec(),
            mode: 0o600,
        };
        let after = Existing {
            bytes: br#"{"reviewq":"test"}"#.to_vec(),
            mode: 0o600,
        };
        stage_file(&config, &before.bytes, before.mode)?;
        let stage = staging_directory(&directory)?;
        stage_file(&stage.path().join("config"), &after.bytes, after.mode)?;
        assert!(same(read(&config)?.as_ref(), Some(&before)));

        let edited = directory.join("edited-stage");
        let edited_bytes = br#"{"number" : 0.1234567890123456789}"#;
        stage_file(&edited, edited_bytes, 0o600)?;
        fs::rename(&edited, &config)?;
        let edited_inode = config.metadata()?.ino();
        assert!(!publish(&config, stage, Some(&before), Some(&after))?);
        assert_eq!(fs::read(&config)?, edited_bytes);
        assert_eq!(config.metadata()?.ino(), edited_inode);
        assert_eq!(directory.read_dir()?.count(), 1);

        // A write between the read and the swap is kept, and the edit is computed again from
        // it instead of failing.
        let mut seen = Vec::new();
        let replaced = replace(&config, |current| {
            let current = current.expect("config exists");
            seen.push(current.bytes.clone());
            if seen.len() == 1 {
                fs::write(&config, br#"{"edited":1}"#)?;
            }
            let mut bytes = current.bytes.clone();
            bytes.extend_from_slice(b" ");
            Ok(Some(Some(Existing { bytes, mode: 0o600 })))
        })?;
        assert!(matches!(
            replaced,
            Replacement::Replaced { verified: Ok(()) }
        ));
        assert_eq!(seen, [edited_bytes.to_vec(), br#"{"edited":1}"#.to_vec()]);
        assert_eq!(fs::read(&config)?, br#"{"edited":1} "#);
        assert_eq!(directory.read_dir()?.count(), 1);
        Ok(())
    }
}
