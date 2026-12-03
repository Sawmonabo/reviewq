//! The rows Claude Code writes to its transcript file: what a row shows, and the result row
//! that answers a question.

use std::collections::BTreeMap;
use std::io::Read;

use reviewq_core::Error;
use reviewq_core::sessions::{Question, request_id, visible};
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::json::{ID_BYTES, NameBudget, date, invalid, object, string};
use reviewq_core::transcripts::file::records::{
    BodySink, Message, Projection, Text, Window, contents,
};
use reviewq_core::transcripts::{QuestionOutcome, VisibleKind, VisiblePartKind};
use reviewq_protocol::ids::{AgentSessionId, InputId};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use crate::providers::claude::questions::{self as wire, MAX_INPUT_BYTES};

pub(super) const ASK_USER_QUESTION: &str = "AskUserQuestion";
const INPUT_WINDOW: Window = Window {
    start: 0,
    limit: MAX_INPUT_BYTES,
    part: None,
};

/// The `type` Claude Code writes on a row.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RecordType {
    User,
    Assistant,
    Attachment,
    DataFlowRecords,
    QueueOperation,
    Other,
}

impl RecordType {
    pub(super) fn read(text: &str) -> Self {
        match text {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "attachment" => Self::Attachment,
            "data-flow-records" => Self::DataFlowRecords,
            "queue-operation" => Self::QueueOperation,
            _ => Self::Other,
        }
    }
}

/// Why the model stopped writing an assistant row.
#[derive(Clone, Copy, Eq, PartialEq)]
enum StopReason {
    EndTurn,
    Other,
}

impl StopReason {
    fn read(text: &str) -> Self {
        match text {
            "end_turn" => Self::EndTurn,
            _ => Self::Other,
        }
    }
}

/// An exact result row can close a question even if its answer was unavailable.
pub(super) struct QuestionResult {
    failed: bool,
    answered: bool,
    selections: BTreeMap<String, Vec<String>>,
}

impl QuestionResult {
    pub(super) fn outcome(self) -> Option<QuestionOutcome> {
        if self.failed {
            Some(QuestionOutcome::Closed)
        } else if self.answered {
            Some(QuestionOutcome::Answered(self.selections))
        } else {
            None
        }
    }
}

pub(super) fn project<R: Read>(
    reader: &mut JsonStreamReader<R>,
    session_id: &AgentSessionId,
    root: Option<&AgentSessionId>,
    window: Window,
    output: &mut BodySink<'_>,
) -> Result<Projection, Error> {
    let mut item = Message {
        question_input: Some((ASK_USER_QUESTION, INPUT_WINDOW)),
        ..Message::default()
    };
    let mut id = None;
    let mut record_type = None;
    let mut message_role = None;
    let mut stop_reason = None;
    let mut stamp = None;
    let mut hidden = false;
    let mut sidechain = false;
    let mut session = None;
    let mut agent = None;
    let mut secret_answer = false;
    let mut parent = None;
    let mut tool_parent = None;
    object(reader, |name, reader| {
        if let Some(flag) = hidden_flag(name, reader) {
            return flag.map(|value| hidden |= value);
        }
        match name {
            "type" => string(reader, ID_BYTES).map(|value| record_type = value),
            "uuid" => string(reader, ID_BYTES).map(|value| id = value),
            "parentUuid" => string(reader, ID_BYTES).map(|value| parent = value),
            "sourceToolAssistantUUID" => string(reader, ID_BYTES).map(|value| tool_parent = value),
            "timestamp" => string(reader, ID_BYTES).map(|value| stamp = date(value)),
            "sessionId" => string(reader, ID_BYTES).map(|value| session = value),
            "agentId" => string(reader, ID_BYTES).map(|value| agent = value),
            "isSidechain" => reader
                .next_bool()
                .map(|value| sidechain = value)
                .map_err(invalid),
            "toolUseResult" if reader.peek().map_err(invalid)? == ValueType::Object => {
                object(reader, |name, reader| {
                    secret_answer |= matches!(name, "answers" | "answer" | "secret");
                    reader.skip_value().map_err(invalid)
                })
            }
            "message" if reader.peek().map_err(invalid)? == ValueType::Object => {
                object(reader, |name, reader| match name {
                    "role" => string(reader, ID_BYTES).map(|value| message_role = value),
                    "stop_reason" => string(reader, ID_BYTES).map(|value| stop_reason = value),
                    "content" => contents(reader, window, &mut item, output),
                    _ => reader.skip_value().map_err(invalid),
                })
            }
            _ => reader.skip_value().map_err(invalid),
        }
    })?;
    let record_type = record_type.as_deref().map(RecordType::read);
    let matched = same_session(
        sidechain,
        session.as_deref(),
        agent.as_deref(),
        session_id,
        root,
    );
    item.final_response = record_type == Some(RecordType::Assistant)
        && stop_reason.as_deref().map(StopReason::read) == Some(StopReason::EndTurn);
    if hidden || !matched {
        return Ok(None);
    }
    if secret_answer {
        item.parts
            .retain(|part| !matches!(part.kind, VisiblePartKind::ToolResult { .. }));
    }
    let kind = match (record_type, message_role.as_deref()) {
        (Some(RecordType::User), Some("user")) if item.text.bytes > 0 => VisibleKind::User,
        (Some(RecordType::User), Some("user")) => VisibleKind::Assistant,
        (Some(RecordType::Assistant), Some("assistant")) => VisibleKind::Assistant,
        _ => return Ok(None),
    };
    if record_type == Some(RecordType::Assistant)
        && let Some(id) = id.as_deref()
    {
        for part in &mut item.parts {
            let VisiblePartKind::ToolCall { call, name, .. } = &part.kind else {
                continue;
            };
            if name != ASK_USER_QUESTION {
                continue;
            }
            let questions = if part.body.bytes <= MAX_INPUT_BYTES as u64 {
                wire::project(&part.body.picked).unwrap_or_default()
            } else {
                Vec::new()
            };
            part.kind = VisiblePartKind::UserQuestion {
                request: request_id(session_id.as_str(), id, call.as_str()),
                questions,
                outcome: None,
            };
            part.body = Text::default();
        }
    }
    item.id = id;
    item.tool_parent = tool_parent.or(parent).and_then(|value| value.parse().ok());
    Ok(Some((item, kind, stamp, None)))
}

pub(super) fn result(
    source: &FileSource,
    input: impl Read,
    assistant: &InputId,
    call: &InputId,
    questions: &[Question],
) -> Option<QuestionResult> {
    let mut reader = JsonStreamReader::new(NameBudget::new(input));
    let mut record_type = None;
    let mut role = None;
    let mut parent = None;
    let mut session = None;
    let mut agent = None;
    let mut sidechain = false;
    let mut hidden = false;
    let mut matched = None;
    let mut duplicate = false;
    let mut selections = BTreeMap::new();
    let mut answered = false;
    object(&mut reader, |field, reader| {
        if let Some(flag) = hidden_flag(field, reader) {
            return flag.map(|value| hidden |= value);
        }
        match field {
            "type" => string(reader, ID_BYTES).map(|value| record_type = value),
            "sourceToolAssistantUUID" => string(reader, ID_BYTES).map(|value| parent = value),
            "sessionId" => string(reader, ID_BYTES).map(|value| session = value),
            "agentId" => string(reader, ID_BYTES).map(|value| agent = value),
            "isSidechain" => reader
                .next_bool()
                .map(|value| sidechain = value)
                .map_err(invalid),
            "message" if reader.peek().map_err(invalid)? == ValueType::Object => {
                object(reader, |field, reader| match field {
                    "role" => string(reader, ID_BYTES).map(|value| role = value),
                    "content" if reader.peek().map_err(invalid)? == ValueType::Array => {
                        reader.begin_array().map_err(invalid)?;
                        while reader.has_next().map_err(invalid)? {
                            let Some(failed) = result_block(reader, call)? else {
                                continue;
                            };
                            duplicate |= matched.replace(failed).is_some();
                        }
                        reader.end_array().map_err(invalid)
                    }
                    _ => reader.skip_value().map_err(invalid),
                })
            }
            "toolUseResult" if reader.peek().map_err(invalid)? == ValueType::Object => {
                object(reader, |field, reader| match field {
                    "answers" if reader.peek().map_err(invalid)? == ValueType::Object => {
                        object(reader, |prompt, reader| {
                            let mut matches = questions
                                .iter()
                                .filter(|question| question.prompt == prompt);
                            let Some(question) =
                                matches.next().filter(|_| matches.next().is_none())
                            else {
                                return reader.skip_value().map_err(invalid);
                            };
                            let value = string(reader, 8192)?;
                            if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                                answered = true;
                                if !question.secret
                                    && let Some(values) = public_answer(question, &value)
                                {
                                    selections.insert(question.id.clone(), values);
                                }
                            }
                            Ok(())
                        })
                    }
                    "response" => string(reader, 8192).map(|value| {
                        answered |= value.is_some_and(|value| !value.trim().is_empty())
                    }),
                    _ => reader.skip_value().map_err(invalid),
                })
            }
            _ => reader.skip_value().map_err(invalid),
        }
    })
    .ok()?;
    reader.consume_trailing_whitespace().ok()?;
    if duplicate
        || hidden
        || !same_session(
            sidechain,
            session.as_deref(),
            agent.as_deref(),
            &source.session_id,
            source.root_session.as_ref(),
        )
        || record_type.as_deref().map(RecordType::read) != Some(RecordType::User)
        || role.as_deref() != Some("user")
        || parent.as_deref() != Some(assistant.as_str())
    {
        return None;
    }
    Some(QuestionResult {
        failed: matched?,
        answered,
        selections,
    })
}

/// Whether a row with these fields belongs to `session_id`: as one of its own rows, or, for a
/// child, as a sidechain row of the root session `root` that names the child.
pub(super) fn same_session(
    sidechain: bool,
    session: Option<&str>,
    agent: Option<&str>,
    session_id: &AgentSessionId,
    root: Option<&AgentSessionId>,
) -> bool {
    match root {
        Some(root) => {
            sidechain && session == Some(root.as_str()) && agent == Some(session_id.as_str())
        }
        None => !sidechain && session == Some(session_id.as_str()),
    }
}

fn result_block<R: Read>(
    reader: &mut JsonStreamReader<R>,
    call: &InputId,
) -> Result<Option<bool>, Error> {
    if reader.peek().map_err(invalid)? != ValueType::Object {
        reader.skip_value().map_err(invalid)?;
        return Ok(None);
    }
    let mut kind = None;
    let mut id = None;
    let mut failed = false;
    object(reader, |field, reader| match field {
        "type" => string(reader, ID_BYTES).map(|value| kind = value),
        "tool_use_id" => string(reader, ID_BYTES).map(|value| id = value),
        "is_error" => reader
            .next_bool()
            .map(|value| failed = value)
            .map_err(invalid),
        _ => reader.skip_value().map_err(invalid),
    })?;
    Ok(
        (kind.as_deref() == Some("tool_result") && id.as_deref() == Some(call.as_str()))
            .then_some(failed),
    )
}

fn public_answer(question: &Question, answer: &str) -> Option<Vec<String>> {
    if !visible(answer, 8192, true) {
        return None;
    }
    let verbatim = || Some(vec![answer.to_owned()]);
    if !question.multi_select
        || question
            .options
            .iter()
            .any(|choice| choice.label.contains(','))
    {
        return verbatim();
    }
    let mut labels = Vec::new();
    for label in answer.split(", ") {
        if labels.contains(&label) || !question.options.iter().any(|choice| choice.label == label) {
            return verbatim();
        }
        labels.push(label);
    }
    Some(labels.into_iter().map(str::to_owned).collect())
}

/// A flag that hides the row, when `name` is one and its value is a boolean; `None` leaves
/// the field to the caller.
fn hidden_flag<R: Read>(
    name: &str,
    reader: &mut JsonStreamReader<R>,
) -> Option<Result<bool, Error>> {
    if !matches!(
        name,
        "isMeta" | "isCompactSummary" | "isVisibleInTranscriptOnly"
    ) {
        return None;
    }
    match reader.peek().map_err(invalid) {
        Ok(ValueType::Boolean) => Some(reader.next_bool().map_err(invalid)),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    }
}
