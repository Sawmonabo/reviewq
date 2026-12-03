//! Codex settings and a conversation's first turn from its verified rollout.

use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::transcripts::file::json::{ID_BYTES, invalid, object, string};
use reviewq_core::transcripts::file::{Cancel, FileSource, locate, reader};
use struson::reader::{JsonReader, ValueType};

use super::envelope::{self, EventType, Level, RecordType};
use super::{CODEX, SEARCH_BYTES};

use crate::providers::codex::descriptor::DESCRIPTOR;

struct Metadata {
    outer: RecordType,
    kind: EventType,
    thread: Option<String>,
    turn: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

pub(crate) async fn codex_turn_settings(
    binding: AgentBinding,
    path: PathBuf,
    turn: String,
) -> Result<Option<(String, String)>, Error> {
    let thread = binding.identity().agent_session_id().to_string();
    scan(binding, path, move |row| {
        let applied = row.outer == RecordType::EventMsg
            && row.kind == EventType::ThreadSettingsApplied
            && row.thread.as_ref() == Some(&thread);
        let context = row.outer == RecordType::TurnContext && row.turn.as_ref() == Some(&turn);
        (applied || context).then(|| row.model.zip(row.effort))
    })
    .await
    .map(Option::flatten)
}

pub(crate) async fn codex_exact_turn_settings(
    binding: AgentBinding,
    path: PathBuf,
    turn: String,
) -> Result<Option<(String, String)>, Error> {
    scan(binding, path, move |row| {
        let exact = row.outer == RecordType::TurnContext && row.turn.as_ref() == Some(&turn);
        exact.then(|| row.model.zip(row.effort))
    })
    .await
    .map(Option::flatten)
}

/// The first turn the conversation's rollout shows, read forward from its opening rows within
/// the search budget. The rollout is found by walking Codex's layout, as a session's
/// transcript is found with no stored path. `None` when there is no rollout, or one read to
/// its end holds no turn; an error when the folder or the rollout cannot be read, two rollouts
/// prove the binding, or the budget ran out first.
pub(crate) async fn codex_first_turn(binding: AgentBinding) -> Result<Option<String>, Error> {
    if !DESCRIPTOR.owns(binding.identity().provider()) {
        return Err(Error::Forbidden);
    }
    let cancel = Cancel::new();
    let stopped = cancel.flag();
    tokio::task::spawn_blocking(move || {
        let Some(source) = locate::discover(&CODEX, &binding, None, &stopped)? else {
            return Ok(None);
        };
        let length = source
            .file
            .metadata()
            .map_err(|_| Error::Unavailable)?
            .len();
        let mut budget = SEARCH_BYTES;
        let mut start = 0;
        while start < length {
            let end = reader::next_line(&source.file, start, length, &mut budget, &stopped)?;
            if let Ok(row) = read(reader::input(&source.file, start, end, &stopped))
                && row.outer == RecordType::EventMsg
                && matches!(row.kind, EventType::TaskStarted | EventType::TurnStarted)
                && let Some(turn) = row.turn
            {
                return Ok(Some(turn));
            }
            start = end;
        }
        Ok(None)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// Resolves the agent's turn boundary immediately preceding an opening item.
pub(super) fn turn_before(
    source: &FileSource,
    mut end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
) -> Result<Option<String>, Error> {
    let mut lines = reader::Lines::new(&source.file, cancelled);
    for _ in 0..reader::MAX_RECORDS {
        if end == 0 || *budget == 0 {
            break;
        }
        let start = lines.previous(end - 1, budget)?;
        let row = read(lines.input(start, end))?;
        if row.turn.is_some()
            && (row.outer == RecordType::TurnContext
                || (row.outer == RecordType::EventMsg
                    && matches!(row.kind, EventType::TaskStarted | EventType::TurnStarted)))
        {
            if row
                .thread
                .as_deref()
                .is_some_and(|thread| thread != source.session_id.as_str())
            {
                return Err(Error::Conflict);
            }
            return Ok(row.turn);
        }
        end = start;
    }
    Ok(None)
}

async fn scan<T: Send + 'static>(
    binding: AgentBinding,
    path: PathBuf,
    mut select: impl FnMut(Metadata) -> Option<T> + Send + 'static,
) -> Result<Option<T>, Error> {
    if !DESCRIPTOR.owns(binding.identity().provider()) {
        return Err(Error::Forbidden);
    }
    let cancel = Cancel::new();
    let stopped = cancel.flag();
    tokio::task::spawn_blocking(move || {
        let source =
            locate::verify(&CODEX, &binding, None, &path, &stopped)?.ok_or(Error::Unavailable)?;
        let length = source
            .file
            .metadata()
            .map_err(|_| Error::Unavailable)?
            .len();
        let mut budget = SEARCH_BYTES;
        let mut end = reader::end_of_line(&source.file, length, &mut budget, &stopped)?;
        let mut lines = reader::Lines::new(&source.file, &stopped);
        while end > 0 {
            let start = lines.previous(end - 1, &mut budget)?;
            if let Ok(row) = read(lines.input(start, end))
                && let Some(value) = select(row)
            {
                return Ok(Some(value));
            }
            end = start;
        }
        Ok(None)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

fn read(input: impl Read) -> Result<Metadata, Error> {
    let mut kind = None;
    let mut row = Metadata {
        outer: RecordType::Other,
        kind: EventType::Other,
        thread: None,
        turn: None,
        model: None,
        effort: None,
    };
    row.outer = envelope::read(input, |level, name, reader| match (level, name) {
        (Level::Payload, "type") => string(reader, ID_BYTES).map(|value| kind = value),
        (Level::Payload, "thread_id") => string(reader, ID_BYTES).map(|value| row.thread = value),
        (Level::Payload, "turn_id") => string(reader, ID_BYTES).map(|value| row.turn = value),
        (Level::Payload, "model") => string(reader, 128).map(|value| row.model = value),
        (Level::Payload, "effort") => string(reader, 64).map(|value| row.effort = value),
        (Level::Payload, "thread_settings")
            if reader.peek().map_err(invalid)? == ValueType::Object =>
        {
            object(reader, |name, reader| match name {
                "model" => string(reader, 128).map(|value| row.model = value),
                "reasoning_effort" => string(reader, 64).map(|value| row.effort = value),
                _ => reader.skip_value().map_err(invalid),
            })
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    row.kind = EventType::of(kind.as_deref());
    Ok(row)
}
