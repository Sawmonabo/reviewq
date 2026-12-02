//! The rows Codex writes to its transcript file, read as the transcript shows them.

use std::io::Read;

use reviewq_core::Error;
use reviewq_core::transcripts::file::json::{
    ID_BYTES, capture, date, display_id, invalid, object, string,
};
use reviewq_core::transcripts::file::records::{
    BodyField, BodySink, Message, Part, Projection, Window, contents,
};
use reviewq_core::transcripts::tools;
use reviewq_core::transcripts::{VisibleKind, VisiblePartKind};
use reviewq_protocol::ids::{AgentSessionId, InputId};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

pub(super) mod claude;
pub(super) mod questions;

#[derive(Default)]
pub(super) struct Event {
    pub(super) kind: Option<String>,
    pub(super) thread: Option<String>,
    pub(super) turn: Option<String>,
    pub(super) item: Message,
    pub(super) call: Option<String>,
    pub(super) tool: Option<String>,
}

/// Reads one Codex row.
pub(super) fn codex<R: Read>(
    reader: &mut JsonStreamReader<R>,
    native: &AgentSessionId,
    window: Window,
    output: &mut BodySink<'_>,
) -> Result<Projection, Error> {
    let mut event = Event::default();
    let mut record_type = None;
    let mut stamp = None;
    object(reader, |name, reader| match name {
        "type" => string(reader, ID_BYTES).map(|value| record_type = value),
        "timestamp" => string(reader, ID_BYTES).map(|value| stamp = date(value)),
        "payload" if reader.peek().map_err(invalid)? == ValueType::Object => {
            object(reader, |name, reader| match name {
                "type" => string(reader, ID_BYTES).map(|value| event.kind = value),
                "thread_id" => string(reader, ID_BYTES).map(|value| event.thread = value),
                "turn_id" => string(reader, ID_BYTES).map(|value| event.turn = value),
                "call_id" => string(reader, ID_BYTES).map(|value| event.call = value),
                "name" => string(reader, ID_BYTES).map(|value| event.tool = value),
                "item" if reader.peek().map_err(invalid)? == ValueType::Object => {
                    codex_item(reader, window, output).map(|value| event.item = value)
                }
                _ => reader.skip_value().map_err(invalid),
            })
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    if record_type.as_deref() == Some("response_item")
        && let Some(opening) = questions::native_opening(&mut event, native)
    {
        return Ok(Some((opening, VisibleKind::Assistant, stamp, event.turn)));
    }
    if record_type.as_deref() != Some("event_msg")
        || event.kind.as_deref() != Some("item_completed")
        || event.thread.as_deref() != Some(native.as_str())
        || event.turn.as_ref().is_none_or(String::is_empty)
    {
        return Ok(None);
    }
    let kind = match event.item.kind.as_deref() {
        Some("UserMessage") => VisibleKind::User,
        Some("AgentMessage") => {
            questions::attach(&mut event, native, output.parts_from);
            event.item.final_response = event.item.phase.as_deref() == Some("final_answer")
                && !event.item.delivered
                && !event.item.moderated;
            VisibleKind::Assistant
        }
        Some("Plan" | "plan") => {
            event.item.parts.push(Part {
                index: 0,
                kind: VisiblePartKind::Plan,
                body: std::mem::take(&mut event.item.text),
            });
            VisibleKind::Assistant
        }
        Some(
            "CommandExecution"
            | "commandExecution"
            | "FileChange"
            | "fileChange"
            | "McpToolCall"
            | "mcpToolCall"
            | "DynamicToolCall"
            | "dynamicToolCall"
            | "WebSearch"
            | "webSearch"
            | "ImageView"
            | "imageView"
            | "CollabAgentToolCall"
            | "collabAgentToolCall",
        ) => {
            let Some(call): Option<InputId> =
                event.item.id.as_deref().and_then(|id| id.parse().ok())
            else {
                return Ok(None);
            };
            let mut name = event
                .item
                .tool
                .take()
                .or_else(|| event.item.kind.clone())
                .unwrap_or_default();
            if name == "wait"
                && matches!(
                    event.item.kind.as_deref(),
                    Some("CollabAgentToolCall" | "collabAgentToolCall")
                )
            {
                event.item = Message {
                    id: event.item.id,
                    status: event.item.status,
                    agent_wait: event.item.sender_thread.as_deref() == Some(native.as_str()),
                    ..Message::default()
                };
                name = "wait_agent".to_owned();
            }
            if !display_id(&name) {
                return Ok(None);
            }
            let state = tools::state(event.item.status.as_deref());
            event.item.parts.push(Part {
                index: 0,
                kind: VisiblePartKind::ToolCall {
                    call: call.clone(),
                    label: tools::label(&name),
                    name,
                    state,
                },
                body: std::mem::take(&mut event.item.argument),
            });
            if event.item.result.bytes > 0 {
                event.item.parts.push(Part {
                    index: 1,
                    kind: VisiblePartKind::ToolResult { call, state },
                    body: std::mem::take(&mut event.item.result),
                });
            }
            VisibleKind::Assistant
        }
        _ => return Ok(None),
    };
    Ok(Some((event.item, kind, stamp, event.turn)))
}

fn codex_item<R: Read>(
    reader: &mut JsonStreamReader<R>,
    window: Window,
    output: &mut BodySink<'_>,
) -> Result<Message, Error> {
    let mut item = Message::default();
    object(reader, |name, reader| match name {
        "type" => string(reader, ID_BYTES).map(|value| item.kind = value),
        "id" => string(reader, ID_BYTES).map(|value| item.id = value),
        "client_id" | "clientId" if reader.peek().map_err(invalid)? == ValueType::String => {
            let marker = capture(
                reader,
                Window {
                    start: 0,
                    limit: 36,
                    part: None,
                },
                0,
                None,
            )?;
            if marker.bytes == 36 {
                item.delivery_id = std::str::from_utf8(&marker.picked)
                    .ok()
                    .and_then(|value| value.parse().ok());
            }
            Ok(())
        }
        "sender_thread_id" => string(reader, ID_BYTES).map(|value| item.sender_thread = value),
        "content" => contents(reader, window, &mut item, output),
        "text" => tools::body(reader, window, output.for_field(BodyField::Text))
            .map(|value| item.text = value),
        "tool" | "name" => string(reader, 128).map(|value| item.tool = value),
        "status" => string(reader, 32).map(|value| item.status = value),
        "phase" => string(reader, 32).map(|value| item.phase = value),
        "moderation" => {
            item.moderated = reader.peek().map_err(invalid)? != ValueType::Null;
            reader.skip_value().map_err(invalid)
        }
        "delivery" => questions::delivery(reader, &mut item),
        "questions" => questions::read(reader).map(|details| item.questions = details),
        "command" | "arguments" | "query" | "changes" | "prompt" if !output.document => {
            item.argument_field = Some(name.to_owned());
            tools::body(
                reader,
                tools::part_window(window, 0),
                output.for_field(BodyField::Named(name.to_owned())),
            )
            .map(|value| item.argument = value)
        }
        "aggregated_output" | "aggregatedOutput" | "result" | "output" if !output.document => {
            item.result_field = Some(name.to_owned());
            tools::body(
                reader,
                tools::part_window(window, 1),
                output.for_field(BodyField::Named(name.to_owned())),
            )
            .map(|value| item.result = value)
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    Ok(item)
}
