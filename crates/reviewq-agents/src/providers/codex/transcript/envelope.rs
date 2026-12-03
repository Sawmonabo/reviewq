//! A Codex rollout row's envelope: the outer `type` and the `payload` object every reader of
//! the rollout walks, and the row read as the transcript shows it.

use std::io::Read;

use reviewq_core::Error;
use reviewq_core::transcripts::file::json::{
    ID_BYTES, NameBudget, capture, date, display_id, invalid, object, string,
};
use reviewq_core::transcripts::file::records::{
    BodyField, BodySink, Message, Part, Projection, Window, contents,
};
use reviewq_core::transcripts::tools;
use reviewq_core::transcripts::{VisibleKind, VisiblePartKind};
use reviewq_protocol::ids::{AgentSessionId, InputId};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use super::{questions, status_state};

/// Which object of the envelope a field is in.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Level {
    Top,
    Payload,
}

/// The outer `type` of a row; a missing or other text is `Other`.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RecordType {
    EventMsg,
    ResponseItem,
    SessionMeta,
    TurnContext,
    Other,
}

impl RecordType {
    fn of(text: Option<&str>) -> Self {
        match text {
            Some("event_msg") => Self::EventMsg,
            Some("response_item") => Self::ResponseItem,
            Some("session_meta") => Self::SessionMeta,
            Some("turn_context") => Self::TurnContext,
            _ => Self::Other,
        }
    }
}

/// The payload `type` of an `event_msg` row.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum EventType {
    ItemCompleted,
    TaskComplete,
    TurnComplete,
    TurnAborted,
    TaskStarted,
    TurnStarted,
    ThreadSettingsApplied,
    Other,
}

impl EventType {
    pub(super) fn of(text: Option<&str>) -> Self {
        match text {
            Some("item_completed") => Self::ItemCompleted,
            Some("task_complete") => Self::TaskComplete,
            Some("turn_complete") => Self::TurnComplete,
            Some("turn_aborted") => Self::TurnAborted,
            Some("task_started") => Self::TaskStarted,
            Some("turn_started") => Self::TurnStarted,
            Some("thread_settings_applied") => Self::ThreadSettingsApplied,
            _ => Self::Other,
        }
    }
}

/// The payload `type` of a `response_item` row.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ResponseType {
    FunctionCall,
    FunctionCallOutput,
    CustomToolCall,
    LocalShellCall,
    Other,
}

impl ResponseType {
    pub(super) fn of(text: Option<&str>) -> Self {
        match text {
            Some("function_call") => Self::FunctionCall,
            Some("function_call_output") => Self::FunctionCallOutput,
            Some("custom_tool_call") => Self::CustomToolCall,
            Some("local_shell_call") => Self::LocalShellCall,
            _ => Self::Other,
        }
    }
}

/// The `type` of a completed item. A tool's two spellings read as one kind; a message is
/// read only in its one spelling.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ItemKind {
    UserMessage,
    AgentMessage,
    Plan,
    CommandExecution,
    FileChange,
    McpToolCall,
    DynamicToolCall,
    WebSearch,
    ImageView,
    CollabAgentToolCall,
    Other,
}

impl ItemKind {
    pub(super) fn of(text: Option<&str>) -> Self {
        match text {
            Some("UserMessage") => Self::UserMessage,
            Some("AgentMessage") => Self::AgentMessage,
            Some("Plan" | "plan") => Self::Plan,
            Some("CommandExecution" | "commandExecution") => Self::CommandExecution,
            Some("FileChange" | "fileChange") => Self::FileChange,
            Some("McpToolCall" | "mcpToolCall") => Self::McpToolCall,
            Some("DynamicToolCall" | "dynamicToolCall") => Self::DynamicToolCall,
            Some("WebSearch" | "webSearch") => Self::WebSearch,
            Some("ImageView" | "imageView") => Self::ImageView,
            Some("CollabAgentToolCall" | "collabAgentToolCall") => Self::CollabAgentToolCall,
            _ => Self::Other,
        }
    }
}

#[derive(Default)]
pub(super) struct Event {
    pub(super) kind: Option<String>,
    pub(super) thread: Option<String>,
    pub(super) turn: Option<String>,
    pub(super) item: Message,
    pub(super) call: Option<String>,
    pub(super) tool: Option<String>,
}

/// Walks one row: the outer `type` is read here, every other field of the row and of its
/// `payload` object is handed to `field`, which reads or skips it. A `payload` that is not an
/// object is skipped.
pub(super) fn walk<R: Read>(
    reader: &mut JsonStreamReader<R>,
    mut field: impl FnMut(Level, &str, &mut JsonStreamReader<R>) -> Result<(), Error>,
) -> Result<RecordType, Error> {
    let mut record_type = None;
    object(reader, |name, reader| match name {
        "type" => string(reader, ID_BYTES).map(|value| record_type = value),
        "payload" if reader.peek().map_err(invalid)? == ValueType::Object => {
            object(reader, |name, reader| field(Level::Payload, name, reader))
        }
        "payload" => reader.skip_value().map_err(invalid),
        _ => field(Level::Top, name, reader),
    })?;
    Ok(RecordType::of(record_type.as_deref()))
}

/// Walks the one row `input` holds, which may end only in whitespace.
pub(super) fn read<R: Read>(
    input: R,
    field: impl FnMut(Level, &str, &mut JsonStreamReader<NameBudget<R>>) -> Result<(), Error>,
) -> Result<RecordType, Error> {
    let mut reader = JsonStreamReader::new(NameBudget::new(input));
    let record_type = walk(&mut reader, field)?;
    reader.consume_trailing_whitespace().map_err(invalid)?;
    Ok(record_type)
}

/// Reads one Codex row.
pub(super) fn read_row<R: Read>(
    reader: &mut JsonStreamReader<R>,
    session: &AgentSessionId,
    window: Window,
    output: &mut BodySink<'_>,
) -> Result<Projection, Error> {
    let mut event = Event::default();
    let mut stamp = None;
    let record_type = walk(reader, |level, name, reader| match (level, name) {
        (Level::Top, "timestamp") => string(reader, ID_BYTES).map(|value| stamp = date(value)),
        (Level::Payload, "type") => string(reader, ID_BYTES).map(|value| event.kind = value),
        (Level::Payload, "thread_id") => string(reader, ID_BYTES).map(|value| event.thread = value),
        (Level::Payload, "turn_id") => string(reader, ID_BYTES).map(|value| event.turn = value),
        (Level::Payload, "call_id") => string(reader, ID_BYTES).map(|value| event.call = value),
        (Level::Payload, "name") => string(reader, ID_BYTES).map(|value| event.tool = value),
        (Level::Payload, "item") if reader.peek().map_err(invalid)? == ValueType::Object => {
            codex_item(reader, window, output).map(|value| event.item = value)
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    if record_type == RecordType::ResponseItem
        && let Some(opening) = questions::parts::question_opening(&mut event, session)
    {
        return Ok(Some((opening, VisibleKind::Assistant, stamp, event.turn)));
    }
    if record_type != RecordType::EventMsg
        || EventType::of(event.kind.as_deref()) != EventType::ItemCompleted
        || event.thread.as_deref() != Some(session.as_str())
        || event.turn.as_ref().is_none_or(String::is_empty)
    {
        return Ok(None);
    }
    let item_kind = ItemKind::of(event.item.kind.as_deref());
    let kind = match item_kind {
        ItemKind::UserMessage => VisibleKind::User,
        ItemKind::AgentMessage => {
            questions::parts::attach(&mut event, session, output.parts_from);
            event.item.final_response = event.item.phase.as_deref() == Some("final_answer")
                && !event.item.delivered
                && !event.item.moderated;
            VisibleKind::Assistant
        }
        ItemKind::Plan => {
            event.item.parts.push(Part {
                index: 0,
                kind: VisiblePartKind::Plan,
                body: std::mem::take(&mut event.item.text),
            });
            VisibleKind::Assistant
        }
        ItemKind::CommandExecution
        | ItemKind::FileChange
        | ItemKind::McpToolCall
        | ItemKind::DynamicToolCall
        | ItemKind::WebSearch
        | ItemKind::ImageView
        | ItemKind::CollabAgentToolCall => {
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
            if name == "wait" && item_kind == ItemKind::CollabAgentToolCall {
                event.item = Message {
                    id: event.item.id,
                    status: event.item.status,
                    agent_wait: event.item.sender_thread.as_deref() == Some(session.as_str()),
                    ..Message::default()
                };
                name = "wait_agent".to_owned();
            }
            if !display_id(&name) {
                return Ok(None);
            }
            let state = status_state(event.item.status.as_deref());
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
        ItemKind::Other => return Ok(None),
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
        "delivery" => questions::parts::delivery(reader, &mut item),
        "questions" => {
            questions::parts::inline_questions(reader).map(|details| item.questions = details)
        }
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
