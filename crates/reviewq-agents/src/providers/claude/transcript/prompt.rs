//! Exact main-loop Claude input readback under a pre-send file witness, and the service's own
//! read of a handed-over prompt when its plugin cannot say.

use std::io::Read;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::{PromptRecord, TranscriptAnchor};
use reviewq_core::sessions::{ArrivedInput, MessageBody};
use reviewq_core::transcripts::file::records::{
    ReadMode, Record, RecordScope, Window, read_record,
};
use reviewq_core::transcripts::file::{locate, position, reader};
use reviewq_core::transcripts::{TranscriptSession, VisibleKind};
use reviewq_protocol::ids::InputId;
use serde::Deserialize;
use serde_json::Value;

use super::CLAUDE;
use super::records::RecordType;

use crate::providers::claude::descriptor::DESCRIPTOR;

const OBSERVATION_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 48_000;
/// The largest `queue-operation` row read: its text is a prompt.
const MAX_QUEUE_ROW: u64 = 2 * MAX_PROMPT_BYTES as u64;

/// A row after the anchor that a prompt's read looks at.
enum After {
    User(Box<Record>),
    Queue(QueueRow),
}

/// A `queue-operation` row: what it did and the text it names.
#[derive(Deserialize)]
struct QueueRow {
    #[serde(rename = "type")]
    kind: String,
    operation: Option<String>,
    #[serde(default)]
    content: Value,
}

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

/// Checks that the prompt's own row, `entry`, follows `anchor` with the text sent. Rows the
/// person typed may come first.
pub(crate) fn claude_confirm_prompt(
    session: &TranscriptSession,
    anchor: &TranscriptAnchor,
    entry: &InputId,
    text: &MessageBody,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    let mut found = Err(Error::Busy);
    after_anchor(session, anchor, cancelled, |row| match row {
        After::User(item) if item.id == *entry => {
            found = match same_text(&item, text) {
                true => Ok(()),
                false => Err(Error::Conflict),
            };
            true
        }
        _ => false,
    })?;
    found
}

/// What the transcript after `anchor` shows of the prompt `text`, read by the service when the
/// plugin that handed it over cannot say: its row, the first user row with its text; else
/// Claude Code's queue records of that text, paired by text as `claude_workflow_opening` pairs
/// them: held while an enqueue is not taken out, and taken back by any operation but
/// `enqueue` and `dequeue`.
pub(crate) fn claude_find_prompt(
    session: &TranscriptSession,
    anchor: &TranscriptAnchor,
    text: &MessageBody,
    cancelled: &AtomicBool,
) -> Result<PromptRecord, Error> {
    let (mut queued, mut removed, mut row) = (0_usize, false, None);
    after_anchor(session, anchor, cancelled, |found| {
        match found {
            After::User(item) if same_text(&item, text) => {
                row = Some(*item);
                return true;
            }
            After::Queue(queue) if queue.content.as_str() == Some(text.as_str()) => {
                match queue.operation.as_deref() {
                    Some("enqueue") => queued += 1,
                    Some("dequeue") => queued = queued.saturating_sub(1),
                    _ if queued > 0 => {
                        queued -= 1;
                        removed = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        false
    })?;
    Ok(match row {
        // A row names no turn of its own: the row is where its turn starts.
        Some(item) => PromptRecord::Row(ArrivedInput {
            turn_id: match item.turn {
                Some(turn) => turn,
                None => item.id.as_str().parse().map_err(|_| Error::Internal)?,
            },
            entry_id: Some(item.id),
        }),
        None if queued > 0 => PromptRecord::Queued,
        None if removed => PromptRecord::Removed,
        None => PromptRecord::Absent,
    })
}

/// Walks the complete rows of the lead's file after `anchor`, in the file's generation, until
/// `visit` says it found what it looks for.
fn after_anchor(
    session: &TranscriptSession,
    anchor: &TranscriptAnchor,
    cancelled: &AtomicBool,
    mut visit: impl FnMut(After) -> bool,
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
        let found = match read_record(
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
        ) {
            Ok(Some(item)) if item.kind == VisibleKind::User => Some(After::User(Box::new(item))),
            _ if next - offset <= MAX_QUEUE_ROW => {
                let mut bytes = Vec::new();
                reader::input(&source.file, offset, next, cancelled)
                    .read_to_end(&mut bytes)
                    .map_err(|_| Error::Unavailable)?;
                serde_json::from_slice::<QueueRow>(&bytes)
                    .ok()
                    .filter(|row| RecordType::read(&row.kind) == RecordType::QueueOperation)
                    .map(After::Queue)
            }
            _ => None,
        };
        if found.is_some_and(&mut visit) {
            return Ok(());
        }
        offset = next;
    }
    Ok(())
}

fn same_text(item: &Record, text: &MessageBody) -> bool {
    item.bytes as usize == text.as_str().len() && item.text.as_slice() == text.as_str().as_bytes()
}
