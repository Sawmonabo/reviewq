//! The marks of one Claude Code row for the stored positions, read from its named fields only:
//! an assistant row that holds a tool call, keyed by its `uuid`, and one whose call sets the
//! plan.

use std::io::Read;

use reviewq_core::Error;
use reviewq_core::transcripts::file::json::{
    ID_BYTES, NameBudget, bounded, display_id, invalid, object,
};
use reviewq_core::transcripts::file::positions::RowMarks;
use reviewq_core::transcripts::tools::label;
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

/// The named fields of one row that its marks come from.
#[derive(Default)]
struct Row {
    kind: Option<String>,
    uuid: Option<String>,
    calls: bool,
    plan: bool,
}

/// The marks of the row `input` holds; a row that is not JSON, or whose `type` or `uuid` is
/// over its limit, marks nothing, and a block whose `name` is over its limit holds no call.
pub(super) fn read(input: impl Read) -> RowMarks {
    let mut reader = JsonStreamReader::new(NameBudget::new(input));
    let mut row = Row::default();
    let read = object(&mut reader, |name, reader| match name {
        "type" => bounded(reader, ID_BYTES).map(|value| row.kind = value),
        "uuid" => bounded(reader, ID_BYTES).map(|value| row.uuid = value),
        "message" if reader.peek().map_err(invalid)? == ValueType::Object => {
            object(reader, |name, reader| match name {
                "content" if reader.peek().map_err(invalid)? == ValueType::Array => {
                    blocks(reader, &mut row)
                }
                _ => reader.skip_value().map_err(invalid),
            })
        }
        _ => reader.skip_value().map_err(invalid),
    })
    .and_then(|()| reader.consume_trailing_whitespace().map_err(invalid));
    let assistant = read.is_ok() && row.kind.as_deref() == Some("assistant");
    RowMarks {
        call_holder: row.uuid.filter(|_| assistant && row.calls),
        plan: assistant && row.plan,
    }
}

/// Reads each content block's `type` and `name`.
fn blocks<R: Read>(reader: &mut JsonStreamReader<R>, row: &mut Row) -> Result<(), Error> {
    reader.begin_array().map_err(invalid)?;
    while reader.has_next().map_err(invalid)? {
        if reader.peek().map_err(invalid)? != ValueType::Object {
            reader.skip_value().map_err(invalid)?;
            continue;
        }
        let (mut kind, mut tool) = (None, None);
        object(reader, |name, reader| match name {
            "type" => bounded(reader, ID_BYTES).map(|value| kind = value),
            "name" => bounded(reader, 128).map(|value| tool = value),
            _ => reader.skip_value().map_err(invalid),
        })?;
        if kind.as_deref() == Some("tool_use")
            && let Some(tool) = tool
        {
            row.calls = true;
            row.plan |= display_id(&tool) && label(&tool) == "Plan";
        }
    }
    reader.end_array().map_err(invalid)
}
