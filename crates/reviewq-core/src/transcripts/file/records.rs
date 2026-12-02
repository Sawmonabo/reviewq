use std::io::{Read, Write};

use reviewq_protocol::api::transcripts::TranscriptToolState;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, InputId, TurnId};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use super::json::{ID_BYTES, NameBudget, capture, display_id, invalid, object, string};
use crate::Error;
use crate::hosts::Question;
use crate::providers::agents::transcript::TranscriptFormat;
use crate::transcripts::page::{VisibleKind, VisiblePartKind};
use crate::transcripts::tools::{self, MAX_PARTS};

pub const MAX_CONTENT_BLOCKS: u16 = 16_384;

/// A projected row: its fields, its kind, its time and its turn.
pub type Projection = Option<(Message, VisibleKind, Option<i64>, Option<String>)>;

/// The JSON reader a projection reads one row with.
pub type RowReader<'a> = JsonStreamReader<NameBudget<&'a mut dyn Read>>;

pub struct Record {
    pub id: InputId,
    pub turn: Option<TurnId>,
    pub delivery_id: Option<DeliveryId>,
    pub at_ms: Option<i64>,
    pub kind: VisibleKind,
    pub final_response: bool,
    pub text: Vec<u8>,
    pub bytes: u64,
    pub native_value: Option<StringSpan>,
    pub parts: Vec<Part>,
    pub tool_parent: Option<InputId>,
    pub tool_calls: Vec<(InputId, String)>,
    pub argument_field: Option<String>,
    pub result_field: Option<String>,
    pub text_blocks: Vec<u16>,
    pub next_part: Option<u16>,
    pub native_question: bool,
    pub agent_wait: bool,
}

pub struct Part {
    pub index: u16,
    pub kind: VisiblePartKind,
    pub body: Text,
}

#[derive(Clone, Copy)]
pub struct Window {
    pub start: u64,
    pub limit: usize,
    pub part: Option<u16>,
}

#[derive(Clone, Eq, PartialEq)]
pub enum BodyField {
    Text,
    CombinedText(Vec<u16>),
    TextBlock(u16),
    InputBlock(u16),
    ResultBlock(u16),
    Named(String),
    WaitDetail(TurnId, Vec<u8>),
}

/// Where a projection writes the body it was asked for, and which parts it keeps.
pub struct BodySink<'a> {
    pub field: BodyField,
    pub target: Option<&'a mut dyn Write>,
    pub parts_from: u16,
    pub parts_limit: u16,
    pub document: bool,
}

impl BodySink<'_> {
    pub fn for_field(&mut self, field: BodyField) -> Option<&mut dyn Write> {
        let selected = self.field == field
            || match (&self.field, &field) {
                (BodyField::CombinedText(blocks), BodyField::TextBlock(index)) => {
                    blocks.binary_search(index).is_ok()
                }
                (BodyField::CombinedText(blocks), BodyField::Text) => blocks.is_empty(),
                _ => false,
            };
        if !selected {
            return None;
        }
        match self.target.as_mut() {
            Some(sink) => Some(&mut **sink),
            None => None,
        }
    }
}

#[derive(Clone, Default)]
pub struct Text {
    pub bytes: u64,
    pub picked: Vec<u8>,
    pub native_value: Option<StringSpan>,
}

#[derive(Clone)]
pub struct StringSpan {
    pub span: std::ops::Range<u64>,
    pub string: bool,
}

/// One row's fields as an agent's projection reads them.
#[derive(Default)]
pub struct Message {
    pub id: Option<String>,
    pub delivery_id: Option<DeliveryId>,
    pub kind: Option<String>,
    pub text: Text,
    pub parts: Vec<Part>,
    pub argument: Text,
    pub result: Text,
    pub tool: Option<String>,
    pub status: Option<String>,
    pub phase: Option<String>,
    pub delivered: bool,
    pub async_delivery: bool,
    pub moderated: bool,
    pub questions: Option<Vec<Question>>,
    pub final_response: bool,
    pub tool_parent: Option<InputId>,
    pub question_input: Option<(&'static str, Window)>,
    pub tool_calls: Vec<(InputId, String)>,
    pub argument_field: Option<String>,
    pub result_field: Option<String>,
    pub text_blocks: Vec<u16>,
    pub next_part: Option<u16>,
    pub native_question: bool,
    pub sender_thread: Option<String>,
    pub agent_wait: bool,
}

pub fn project(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    offset: u64,
    limit: usize,
) -> Option<Record> {
    project_window(
        format,
        input,
        native,
        root_session,
        Window {
            start: offset,
            limit,
            part: None,
        },
    )
}

pub fn project_window(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    window: Window,
) -> Option<Record> {
    project_to(
        format,
        input,
        native,
        root_session,
        window,
        &mut BodySink {
            field: BodyField::Text,
            target: None,
            parts_from: 0,
            parts_limit: MAX_PARTS,
            document: false,
        },
    )
    .ok()
    .flatten()
}

pub fn stream_body(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    field: BodyField,
    output: &mut dyn Write,
) -> Option<Record> {
    let mut sink = BodySink {
        field,
        target: Some(output),
        parts_from: 0,
        parts_limit: MAX_PARTS,
        document: false,
    };
    let record = project_to(
        format,
        input,
        native,
        root_session,
        Window {
            start: 0,
            limit: 0,
            part: None,
        },
        &mut sink,
    )
    .ok()??;
    if let BodyField::WaitDetail(turn, body) = &sink.field {
        if !record.agent_wait || record.turn.as_ref() != Some(turn) {
            return None;
        }
        sink.target?.write_all(body).ok()?;
    }
    Some(record)
}

pub fn project_parts(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    first: u16,
) -> Option<Record> {
    project_to(
        format,
        input,
        native,
        root_session,
        Window {
            start: 0,
            limit: 256,
            part: None,
        },
        &mut BodySink {
            field: BodyField::Text,
            target: None,
            parts_from: first,
            parts_limit: MAX_PARTS,
            document: false,
        },
    )
    .ok()
    .flatten()
}

/// Keep bounded field identities and lengths, without retaining body bytes.
pub fn project_search(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
) -> Result<Option<Record>, Error> {
    project_to(
        format,
        input,
        native,
        root_session,
        Window {
            start: 0,
            limit: 0,
            part: None,
        },
        &mut BodySink {
            field: BodyField::Text,
            target: None,
            parts_from: 0,
            parts_limit: 16_384,
            document: false,
        },
    )
}

/// Locate only original Markdown strings. A structured tool body can share
/// this JSONL record without ever being decoded as a display body here.
pub fn project_document(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    part: Option<u16>,
) -> Result<Option<Record>, Error> {
    project_to(
        format,
        input,
        native,
        root_session,
        Window {
            start: 0,
            limit: 0,
            part,
        },
        &mut BodySink {
            field: BodyField::Text,
            target: None,
            parts_from: 0,
            parts_limit: 16_384,
            document: true,
        },
    )
}

fn project_to(
    format: &dyn TranscriptFormat,
    input: impl Read,
    native: &AgentSessionId,
    root_session: Option<&AgentSessionId>,
    window: Window,
    output: &mut BodySink<'_>,
) -> Result<Option<Record>, Error> {
    let mut input = input;
    let mut reader: RowReader<'_> =
        JsonStreamReader::new(NameBudget::new(&mut input as &mut dyn Read));
    let result = format.project(&mut reader, native, root_session, window, output);
    let Some((mut item, kind, at_ms, turn)) = result? else {
        return Ok(None);
    };
    reader.consume_trailing_whitespace().map_err(invalid)?;
    let id = item
        .id
        .ok_or(Error::Unavailable)?
        .parse()
        .map_err(invalid)?;
    if item.text.bytes == 0
        && item.parts.is_empty()
        && item.next_part.is_none()
        && !item.native_question
    {
        return Ok(None);
    }
    if !output.document
        && output.parts_from == 0
        && item.next_part.is_none()
        && item
            .parts
            .iter()
            .all(|part| part.index < MAX_PARTS && matches!(part.kind, VisiblePartKind::Text(_)))
    {
        item.parts.clear();
    } else {
        for part in &mut item.parts {
            if matches!(part.kind, VisiblePartKind::Text(_)) {
                part.kind = VisiblePartKind::Text(kind);
            }
        }
    }
    Ok(Some(Record {
        id,
        turn: turn.and_then(|value| value.parse().ok()),
        delivery_id: match kind {
            VisibleKind::User => item.delivery_id,
            VisibleKind::Assistant => None,
        },
        at_ms,
        kind,
        final_response: item.final_response,
        text: item.text.picked,
        bytes: item.text.bytes,
        native_value: item.text.native_value,
        parts: item.parts,
        tool_parent: item.tool_parent,
        tool_calls: item.tool_calls,
        argument_field: item.argument_field,
        result_field: item.result_field,
        text_blocks: item.text_blocks,
        next_part: item.next_part,
        native_question: item.native_question,
        agent_wait: item.agent_wait,
    }))
}

pub fn contents<R: Read>(
    reader: &mut JsonStreamReader<R>,
    window: Window,
    item: &mut Message,
    output: &mut BodySink<'_>,
) -> Result<(), Error> {
    match reader.peek().map_err(invalid)? {
        ValueType::String => {
            item.text = capture(reader, window, 0, output.for_field(BodyField::Text))?;
            Ok(())
        }
        ValueType::Array => {
            reader.begin_array().map_err(invalid)?;
            let mut index = 0_u16;
            while reader.has_next().map_err(invalid)? {
                if index >= MAX_CONTENT_BLOCKS {
                    return Err(Error::PayloadTooLarge);
                }
                block(reader, window, index, item, output)?;
                index = index.saturating_add(1);
            }
            reader.end_array().map_err(invalid)
        }
        _ => reader.skip_value().map_err(invalid),
    }
}

fn block<R: Read>(
    reader: &mut JsonStreamReader<R>,
    window: Window,
    index: u16,
    item: &mut Message,
    output: &mut BodySink<'_>,
) -> Result<(), Error> {
    if reader.peek().map_err(invalid)? != ValueType::Object {
        return reader.skip_value().map_err(invalid);
    }
    let mut kind = None;
    let mut name = None;
    let mut call = None;
    let mut error = false;
    let mut plain = Text::default();
    let mut body = Text::default();
    let retained = (output.parts_from..output.parts_from.saturating_add(output.parts_limit))
        .contains(&index)
        || window.part == Some(index)
        || matches!(output.field,BodyField::TextBlock(at)|BodyField::InputBlock(at)|BodyField::ResultBlock(at) if index==at);
    let preview_window = tools::part_window(window, index);
    object(reader, |field, reader| match field {
        "type" => string(reader, ID_BYTES).map(|value| kind = value),
        "name" if retained => string(reader, 128).map(|value| name = value),
        "id" | "tool_use_id" if retained => string(reader, 128).map(|value| call = value),
        "is_error" if reader.peek().map_err(invalid)? == ValueType::Boolean => {
            error = reader.next_bool().map_err(invalid)?;
            Ok(())
        }
        "text" | "output_text" if reader.peek().map_err(invalid)? == ValueType::String => capture(
            reader,
            if window.part.is_some() {
                preview_window
            } else {
                window
            },
            if window.part.is_some() {
                0
            } else {
                item.text.bytes
            },
            output.for_field(BodyField::TextBlock(index)),
        )
        .map(|value| plain = value),
        "input" if retained && !output.document => {
            let wide = item.question_input.filter(|(tool, _)| {
                name.as_deref().is_none_or(|name| name == *tool) && output.target.is_none()
            });
            let input_window = wide.map_or(preview_window, |(_, window)| window);
            tools::body(
                reader,
                input_window,
                output.for_field(BodyField::InputBlock(index)),
            )
            .map(|value| body = value)
        }
        "content" if retained && !output.document => tools::body(
            reader,
            preview_window,
            output.for_field(BodyField::ResultBlock(index)),
        )
        .map(|value| body = value),
        _ => reader.skip_value().map_err(invalid),
    })?;
    if !retained
        && index >= output.parts_from
        && item.next_part.is_none()
        && matches!(
            kind.as_deref(),
            Some("Text" | "text" | "input_text" | "output_text" | "tool_use" | "tool_result")
        )
    {
        item.next_part = Some(index);
    }
    let part = match kind.as_deref() {
        Some("Text" | "text" | "input_text" | "output_text") => {
            if plain.bytes > 0 {
                item.text_blocks.push(index);
                item.text.native_value = if item.text.bytes == 0 {
                    plain.native_value.clone()
                } else {
                    None
                };
            }
            item.text.bytes = item
                .text
                .bytes
                .checked_add(plain.bytes)
                .ok_or(Error::PayloadTooLarge)?;
            if window.part.is_none() {
                item.text.picked.extend_from_slice(&plain.picked);
            }
            plain.picked.truncate(preview_window.limit);
            Part {
                index,
                kind: VisiblePartKind::Text(VisibleKind::Assistant),
                body: plain,
            }
        }
        Some("tool_use") => {
            let Some(call): Option<InputId> = call.and_then(|id| id.parse().ok()) else {
                return Ok(());
            };
            let Some(name) = name.filter(|value| display_id(value)) else {
                return Ok(());
            };
            item.tool_calls.push((call.clone(), name.clone()));
            let label = tools::label(&name);
            let kind = match label {
                "Plan" => VisiblePartKind::Plan,
                _ => VisiblePartKind::ToolCall {
                    call,
                    name,
                    label,
                    state: TranscriptToolState::Unknown,
                },
            };
            if item.question_input.is_none() || label != "UserQuestion" {
                body.picked.truncate(preview_window.limit);
            }
            Part { index, kind, body }
        }
        Some("tool_result") => {
            let Some(call): Option<InputId> = call.and_then(|id| id.parse().ok()) else {
                return Ok(());
            };
            Part {
                index,
                kind: VisiblePartKind::ToolResult {
                    call,
                    state: if error {
                        TranscriptToolState::Failed
                    } else {
                        TranscriptToolState::Completed
                    },
                },
                body,
            }
        }
        _ => return Ok(()),
    };
    if retained {
        item.parts.push(part);
    }
    Ok(())
}
