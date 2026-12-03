//! The latest typed terminal failure of a Codex lead's rollout, which recovery resumes.

use std::io::Read;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::transcripts::TerminalFailure;
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::json::{ID_BYTES, invalid, string};
use reviewq_core::transcripts::file::reader;
use struson::reader::{JsonReader, ValueType};

use super::envelope::{self, EventType, Level, RecordType};

struct Event {
    kind: EventType,
    thread: Option<String>,
    turn: Option<String>,
    typed_error: bool,
    completed_at_ms: Option<i64>,
}

/// Inspect the last lifecycle boundary in the verified Codex transcript. A
/// more recent start, normal completion or abort supersedes an older failure.
pub(super) fn terminal_failure(
    source: &FileSource,
    high_water: u64,
    cancelled: &AtomicBool,
) -> Option<TerminalFailure> {
    let mut remaining = 8 * 1024 * 1024;
    let mut lines = reader::Lines::new(&source.file, cancelled);
    let mut end = high_water;
    for _ in 0..256 {
        if end == 0 {
            break;
        }
        let start = lines.previous(end - 1, &mut remaining).ok()?;
        let item = event(lines.input(start, end)).ok()?;
        end = start;
        if item
            .thread
            .as_deref()
            .is_some_and(|thread| thread != source.session_id.as_str())
        {
            continue;
        }
        match item.kind {
            EventType::TaskComplete | EventType::TurnComplete => {
                return item.typed_error.then_some(TerminalFailure {
                    turn: item.turn?.parse().ok()?,
                    completed_at_ms: item.completed_at_ms?,
                });
            }
            EventType::TaskStarted | EventType::TurnStarted | EventType::TurnAborted => {
                return None;
            }
            _ => {}
        }
    }
    None
}

/// Reads one rollout line. Only an `event_msg` keeps its payload type.
fn event(input: impl Read) -> Result<Event, Error> {
    let mut kind = None;
    let mut result = Event {
        kind: EventType::Other,
        thread: None,
        turn: None,
        typed_error: false,
        completed_at_ms: None,
    };
    let record_type = envelope::read(input, |level, name, reader| match (level, name) {
        (Level::Payload, "type") => string(reader, ID_BYTES).map(|value| kind = value),
        (Level::Payload, "thread_id") => {
            string(reader, ID_BYTES).map(|value| result.thread = value)
        }
        (Level::Payload, "turn_id") => string(reader, ID_BYTES).map(|value| result.turn = value),
        (Level::Payload, "error") => {
            result.typed_error = reader.peek().map_err(invalid)? == ValueType::Object;
            reader.skip_value().map_err(invalid)
        }
        (Level::Payload, "completed_at")
            if reader.peek().map_err(invalid)? == ValueType::Number =>
        {
            result.completed_at_ms = reader
                .next_number_as_string()
                .map_err(invalid)?
                .parse::<i64>()
                .ok()
                .filter(|time| *time > 0)
                .and_then(|time| time.checked_mul(1000));
            Ok(())
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    if record_type == RecordType::EventMsg {
        result.kind = EventType::of(kind.as_deref());
    }
    Ok(result)
}
