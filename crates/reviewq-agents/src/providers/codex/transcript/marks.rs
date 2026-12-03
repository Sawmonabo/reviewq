//! The marks of one Codex rollout row for the stored positions, read from its named fields
//! only: a completed plan item, or a call of the plan tool.

use std::io::Read;

use reviewq_core::Error;
use reviewq_core::transcripts::file::json::{ID_BYTES, bounded, invalid, object};
use reviewq_core::transcripts::file::positions::RowMarks;
use struson::reader::{JsonReader, ValueType};

use super::envelope::{self, EventType, ItemKind, Level, RecordType, ResponseType};

/// The tool a Codex agent sets its plan with.
const PLAN_TOOL: &str = "update_plan";

/// The marks of the row `input` holds; a row that is not JSON, or whose named fields are over
/// their limits, marks nothing.
pub(super) fn read(input: impl Read) -> RowMarks {
    let (mut kind, mut tool, mut item) = (None, None, None);
    let record_type = envelope::read(input, |level, name, reader| match (level, name) {
        (Level::Payload, "type") => bounded(reader, ID_BYTES).map(|value| kind = value),
        (Level::Payload, "name") => bounded(reader, 128).map(|value| tool = value),
        (Level::Payload, "item") if reader.peek().map_err(invalid)? == ValueType::Object => {
            object(reader, |name, reader| match name {
                "type" => bounded(reader, ID_BYTES).map(|value| item = value),
                _ => reader.skip_value().map_err(invalid),
            })
        }
        _ => reader.skip_value().map_err(invalid),
    });
    let plan = match record_type {
        Ok(RecordType::EventMsg) => {
            EventType::of(kind.as_deref()) == EventType::ItemCompleted
                && ItemKind::of(item.as_deref()) == ItemKind::Plan
        }
        Ok(RecordType::ResponseItem) => {
            ResponseType::of(kind.as_deref()) == ResponseType::FunctionCall
                && tool.as_deref() == Some(PLAN_TOOL)
        }
        Ok(_) | Err::<_, Error>(_) => false,
    };
    RowMarks {
        call_holder: None,
        plan,
    }
}
