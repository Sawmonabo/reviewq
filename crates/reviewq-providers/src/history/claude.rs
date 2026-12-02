//! Exact main-loop Claude input readback under a pre-send file witness.

use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::history::{HistorySession, VisibleKind};
use reviewq_core::hosts::MessageBody;
use reviewq_core::hosts::identity::HostProvider;
use reviewq_core::providers::agents::provider::TranscriptAnchor;
use reviewq_protocol::ids::InputId;

use super::{file, locator, records};

const OBSERVATION_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NATIVE_PROMPT_BYTES: usize = 48_000;

pub(crate) fn claude_anchor(
    session: &HistorySession,
    cancelled: &AtomicBool,
) -> Result<TranscriptAnchor, Error> {
    if session.parent.is_some() || session.binding.identity().provider() != HostProvider::Claude {
        return Err(Error::Forbidden);
    }
    let source = locator::locate(session, cancelled)?.ok_or(Error::NotFound)?;
    let length = source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len();
    let mut budget = OBSERVATION_BYTES;
    let complete = file::end_of_line(&source.file, length, &mut budget, cancelled)?;
    if complete == 0 || complete != length {
        return Err(Error::Busy);
    }
    Ok(TranscriptAnchor {
        source_generation: file::generation(&source)?,
        file: file::file_position(&source.file, complete, complete)?,
    })
}

pub(crate) fn claude_confirm_prompt(
    session: &HistorySession,
    anchor: &TranscriptAnchor,
    entry: &InputId,
    text: &MessageBody,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    if session.parent.is_some() || session.binding.identity().provider() != HostProvider::Claude {
        return Err(Error::Forbidden);
    }
    let source = locator::locate(session, cancelled)?.ok_or(Error::NotFound)?;
    let length = source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len();
    if file::generation(&source)? != anchor.source_generation {
        return Err(Error::Conflict);
    }
    let mut budget = OBSERVATION_BYTES;
    let complete = file::end_of_line(&source.file, length, &mut budget, cancelled)?;
    file::verify_position(&source.file, &anchor.file, complete).map_err(|_| Error::Conflict)?;
    let mut offset = anchor.file.offset;
    while offset < complete {
        let next = file::next_line(&source.file, offset, complete, &mut budget, cancelled)?;
        if next <= offset {
            return Err(Error::Unavailable);
        }
        if let Some(item) = records::project(
            HostProvider::Claude,
            file::input(&source.file, offset, next, cancelled),
            &source.native_id,
            None,
            0,
            MAX_NATIVE_PROMPT_BYTES + 1,
        ) && item.kind == VisibleKind::User
        {
            if item.id != *entry
                || item.bytes as usize != text.as_str().len()
                || item.text.as_slice() != text.as_str().as_bytes()
            {
                return Err(Error::Conflict);
            }
            return Ok(());
        }
        offset = next;
    }
    Err(Error::Busy)
}
