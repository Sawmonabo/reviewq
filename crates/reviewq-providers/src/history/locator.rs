//! Finding and proving the transcript file of a Codex or Claude session.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::SessionProof;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::transcripts::file::locate::{
    self, IDENTITY_SCAN_BYTES, MAX_DISCOVERY_ENTRIES, fs_error,
};
use reviewq_core::transcripts::file::{position, reader};
use reviewq_core::transcripts::{SourceAnchor, TranscriptParent, TranscriptSession};
use reviewq_protocol::ids::AgentSessionId;
use reviewq_utils::fs::AbsolutePath;

use super::format::{CLAUDE, CODEX};
use super::identity;

pub(crate) async fn verified_codex_source(
    binding: AgentBinding,
    path: PathBuf,
    parent: Option<TranscriptParent>,
) -> Result<Option<AbsolutePath>, Error> {
    tokio::task::spawn_blocking(move || {
        let cancelled = AtomicBool::new(false);
        if locate::verify(&CODEX, &binding, parent.as_ref(), &path, &cancelled)?.is_none() {
            return Ok(None);
        }
        AbsolutePath::from_canonical(path)
            .map(Some)
            .map_err(|_| Error::Forbidden)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(crate) async fn verify_codex_live_source(
    session: TranscriptSession,
    path: AbsolutePath,
    anchor: SourceAnchor,
) -> Result<(), Error> {
    tokio::task::spawn_blocking(move || {
        let stopped = AtomicBool::new(false);
        let source = locate::verify(
            &CODEX,
            &session.binding,
            session.parent.as_ref(),
            path.as_path(),
            &stopped,
        )?
        .ok_or(Error::NotFound)?;
        let length = source.file.metadata().map_err(fs_error)?.len();
        if position::generation(&source)? != anchor.generation {
            return Err(Error::CursorExpired);
        }
        position::verify_position(&source.file, &anchor.file, length)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(crate) fn verified_claude_source(
    binding: &AgentBinding,
    path: Option<&AbsolutePath>,
    cancelled: &AtomicBool,
) -> Result<Option<AbsolutePath>, Error> {
    let source = match path {
        Some(path) => locate::verify(&CLAUDE, binding, None, path.as_path(), cancelled)?,
        None => locate::discover(&CLAUDE, binding, None, cancelled)?,
    };
    source
        .map(|source| AbsolutePath::from_canonical(source.path).map_err(|_| Error::Forbidden))
        .transpose()
}

/// The file of the Claude lead conversation `binding` names, for a link or a report of it.
/// It is `path` when rows there prove the binding, the file found for the conversation under
/// the profile's project folders when `path` holds no conversation, and `path` itself when
/// none is found or the folders cannot be searched: Claude Code writes a conversation's file
/// only with its first row. `None` when `path` holds another conversation, or no path is
/// given and no file is found. A path kept unwritten proves nothing, and every read of the
/// file proves its rows.
pub(crate) fn claude_lead_source(
    binding: &AgentBinding,
    path: Option<&AbsolutePath>,
    cancelled: &AtomicBool,
) -> Result<Option<AbsolutePath>, Error> {
    let Some(path) = path else {
        return verified_claude_source(binding, None, cancelled);
    };
    Ok(
        match locate::check(&CLAUDE, binding, None, path.as_path(), cancelled)? {
            locate::Check::Proven(_) => Some(path.clone()),
            locate::Check::Unwritten => verified_claude_source(binding, None, cancelled)
                .ok()
                .flatten()
                .or_else(|| Some(path.clone())),
            locate::Check::Other => None,
        },
    )
}

/// Reads the exact user's requested lead UUID in this profile. The cwd comes from
/// the native row, since the configured review checkout is a separate choice.
pub(crate) fn inspect_claude_lead(
    profile: AbsolutePath,
    native: AgentSessionId,
    cancelled: &AtomicBool,
) -> Result<SessionProof, Error> {
    let identity = AgentIdentity::new(HostProvider::Claude, profile, native);
    let profile_root = identity.profile().as_path();
    let projects = profile_root.join("projects");
    let directory = match fs::symlink_metadata(&projects) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(&projects).map_err(fs_error)?,
        Ok(_) => return Err(Error::Forbidden),
        Err(error) => return Err(fs_error(error)),
    };
    let filename = format!("{}.jsonl", identity.native_id());
    let mut found = None;
    for (index, directory) in directory.enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        if index >= MAX_DISCOVERY_ENTRIES {
            return Err(Error::SessionFolderTooLarge);
        }
        let directory = directory.map_err(fs_error)?;
        if !directory.file_type().map_err(fs_error)?.is_dir() {
            continue;
        }
        let candidate = directory.path().join(&filename);
        let rel = candidate
            .strip_prefix(profile_root)
            .map_err(|_| Error::Forbidden)?;
        let Some(file) = locate::source_file(profile_root, rel)? else {
            continue;
        };
        let length = file.metadata().map_err(fs_error)?.len();
        let mut budget = IDENTITY_SCAN_BYTES;
        let mut offset = 0;
        for _ in 0..64 {
            if offset == length {
                break;
            }
            let end = reader::next_line(&file, offset, length, &mut budget, cancelled)?;
            let record = identity::read(
                HostProvider::Claude,
                reader::input(&file, offset, end, cancelled),
            );
            offset = end;
            let Ok(record) = record else {
                continue;
            };
            if record.sidechain || record.session.as_deref() != Some(identity.native_id().as_str())
            {
                continue;
            }
            let Some(cwd) = record.cwd.filter(|cwd| cwd.is_absolute()) else {
                continue;
            };
            let cwd = cwd.canonicalize().map_err(fs_error)?;
            if !cwd.is_dir() {
                return Err(Error::NotFound);
            }
            let binding = AgentBinding::new(
                identity.clone(),
                AbsolutePath::from_canonical(cwd).map_err(|_| Error::Forbidden)?,
            );
            let source = verified_claude_source(
                &binding,
                Some(&AbsolutePath::from_canonical(candidate).map_err(|_| Error::Forbidden)?),
                cancelled,
            )?
            .ok_or(Error::Conflict)?;
            if found.is_some() {
                return Err(Error::Conflict);
            }
            found = Some(SessionProof {
                binding,
                source: Some(source),
                activity: None,
                metadata: Default::default(),
            });
            break;
        }
    }
    found.ok_or(Error::NotFound)
}

pub(crate) fn verified_claude_child(
    root: &TranscriptSession,
    child: &AgentBinding,
    cancelled: &AtomicBool,
) -> Result<AbsolutePath, Error> {
    let parent = root.binding.identity();
    let child_identity = child.identity();
    if root.parent.is_some()
        || parent.provider() != HostProvider::Claude
        || child_identity.provider() != HostProvider::Claude
        || parent.profile() != child_identity.profile()
        || parent.native_id() == child_identity.native_id()
    {
        return Err(Error::Forbidden);
    }
    let id = child_identity.native_id().as_str();
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(Error::InvalidRequest);
    }
    let path = root.source.as_ref().ok_or(Error::NotFound)?.as_path();
    let candidate = path
        .with_extension("")
        .join("subagents")
        .join(format!("agent-{id}.jsonl"));
    let relation = TranscriptParent {
        session_key: root.target.session_key().clone(),
        session_id: parent.native_id().clone(),
        root_session_id: None,
        source: root.source.clone(),
    };
    let source = locate::verify(&CLAUDE, child, Some(&relation), &candidate, cancelled)?
        .ok_or(Error::NotFound)?;
    AbsolutePath::from_canonical(source.path).map_err(|_| Error::Forbidden)
}

#[cfg(test)]
mod tests;
