//! Exact main-loop Claude input readback under a pre-send file witness.

use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::TranscriptAnchor;
use reviewq_core::sessions::MessageBody;
use reviewq_core::transcripts::file::records::{ReadMode, RecordScope, Window, read_record};
use reviewq_core::transcripts::file::{locate, position, reader};
use reviewq_core::transcripts::{TranscriptSession, VisibleKind};
use reviewq_protocol::ids::InputId;

use super::CLAUDE;

use crate::providers::claude::descriptor::DESCRIPTOR;

const OBSERVATION_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 48_000;

/// The end of the lead's file before a prompt is sent, which the prompt's readback starts
/// from.
pub(crate) fn claude_anchor(
    session: &TranscriptSession,
    cancelled: &AtomicBool,
) -> Result<TranscriptAnchor, Error> {
    if session.parent.is_some() || !DESCRIPTOR.owns(session.binding.identity().provider()) {
        return Err(Error::Forbidden);
    }
    let source = locate::open(&CLAUDE, session, cancelled)?.ok_or(Error::NotFound)?;
    let length = source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len();
    let mut budget = OBSERVATION_BYTES;
    let complete = reader::end_of_line(&source.file, length, &mut budget, cancelled)?;
    if complete == 0 || complete != length {
        return Err(Error::Busy);
    }
    Ok(TranscriptAnchor {
        source_generation: position::generation(&source)?,
        file: position::file_position(&source.file, complete, complete)?,
    })
}

/// Checks that the first user row after `anchor` is the prompt sent, with `entry` as its ID.
pub(crate) fn claude_confirm_prompt(
    session: &TranscriptSession,
    anchor: &TranscriptAnchor,
    entry: &InputId,
    text: &MessageBody,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    if session.parent.is_some() || !DESCRIPTOR.owns(session.binding.identity().provider()) {
        return Err(Error::Forbidden);
    }
    let source = locate::open(&CLAUDE, session, cancelled)?.ok_or(Error::NotFound)?;
    let length = source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len();
    if position::generation(&source)? != anchor.source_generation {
        return Err(Error::Conflict);
    }
    let mut budget = OBSERVATION_BYTES;
    let complete = reader::end_of_line(&source.file, length, &mut budget, cancelled)?;
    position::verify_position(&source.file, &anchor.file, complete).map_err(|_| Error::Conflict)?;
    let mut offset = anchor.file.offset;
    while offset < complete {
        let next = reader::next_line(&source.file, offset, complete, &mut budget, cancelled)?;
        if next <= offset {
            return Err(Error::Unavailable);
        }
        if let Ok(Some(item)) = read_record(
            &CLAUDE,
            reader::input(&source.file, offset, next, cancelled),
            RecordScope {
                session: &source.session_id,
                root: None,
            },
            ReadMode::Window(Window {
                start: 0,
                limit: MAX_PROMPT_BYTES + 1,
                part: None,
            }),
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
