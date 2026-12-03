//! The session's current plan: its last plan part and the tasks the agent keeps, or else the
//! tasks its plan part's text lists.

use reviewq_protocol::api::transcripts::navigation::{self as wire, PlanItem, TranscriptPlan};
use reviewq_protocol::api::transcripts::{PlanTaskStatus, TranscriptAvailability, TranscriptPart};
use reviewq_protocol::ids::{InputId, RunId, SessionKey, TranscriptGeneration, TranscriptItemId};
use reviewq_protocol::reply::Success;
use struson::reader::{JsonReader, JsonStreamReader, ReaderError, ValueType};

use super::browser_json::{self, js_trim, js_trim_start, longer_than_utf16};
use super::output::visible_part;
use super::page::VisiblePart;
use super::{State, Transcripts};
use crate::Error;
use crate::actor::Actor;

/// UTF-16 units of plan text read for tasks; a longer text shows as it is.
const MAX_PLAN_TEXT_UNITS: usize = 64_000;
/// Tasks a plan's text may list.
const MAX_PLAN_TASKS: usize = 100;

pub struct Plan {
    pub generation: String,
    pub entry: Option<(InputId, VisiblePart)>,
    pub tasks: Option<Vec<PlanTask>>,
}

pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub status: PlanTaskStatus,
}

/// Tasks read from a plan part's text, with the note the agent wrote above them.
struct TextPlan {
    tasks: Vec<wire::PlanTask>,
    explanation: Option<String>,
}

/// A field of a plan's text that the tasks are read from.
enum PlanField {
    Plan,
    Explanation,
    Step,
    Status,
    Other,
}

impl Transcripts<'_> {
    /// The session's current plan: from the agent's file, or else its live transcript.
    pub async fn plan(
        &self,
        state: &State,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> Result<Success<TranscriptPlan>, Error> {
        let source = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let loaded = match state.files.plan(source.value.clone()).await? {
            Some(plan) => plan,
            None => {
                state
                    .live
                    .as_ref()
                    .ok_or(Error::Unavailable)?
                    .plan(source.value.clone())
                    .await?
            }
        };
        if self
            .session(actor, run.clone(), session.clone())
            .await?
            .value
            != source.value
        {
            return Err(Error::CursorExpired);
        }
        let plan = loaded
            .entry
            .map(|(id, part)| {
                Ok::<_, Error>(PlanItem {
                    entry_id: TranscriptItemId::new(id.as_str()).map_err(|_| Error::Internal)?,
                    part: visible_part(
                        self.core,
                        state
                            .files
                            .format(source.value.binding.identity().provider()),
                        &run,
                        &session,
                        &part,
                    )?,
                })
            })
            .transpose()?;
        let written = match &loaded.tasks {
            Some(tasks) if !tasks.is_empty() => None,
            _ => plan
                .as_ref()
                .and_then(|plan| part_text(&plan.part))
                .and_then(from_text),
        };
        let (tasks, explanation) = match written {
            Some(written) => (Some(written.tasks), written.explanation),
            None => (
                loaded.tasks.map(|tasks| {
                    tasks
                        .into_iter()
                        .map(|task| wire::PlanTask {
                            id: task.id,
                            title: task.title,
                            status: task.status,
                        })
                        .collect()
                }),
                None,
            ),
        };
        Ok(Success {
            data: TranscriptPlan {
                run_id: run.clone(),
                session_key: session.clone(),
                generation: TranscriptGeneration::new(&loaded.generation)
                    .map_err(|_| Error::Internal)?,
                availability: TranscriptAvailability::Available,
                plan,
                tasks,
                explanation,
            },
            cursor: source.cursor,
        })
    }
}

/// The text a plan part shows.
fn part_text(part: &TranscriptPart) -> Option<&str> {
    match part {
        TranscriptPart::UserPrompt { text, .. }
        | TranscriptPart::AssistantText { text, .. }
        | TranscriptPart::ToolCall { text, .. }
        | TranscriptPart::ToolResult { text, .. }
        | TranscriptPart::Plan { text, .. }
        | TranscriptPart::Assignment { text, .. } => Some(text.as_str()),
        TranscriptPart::UserQuestion { .. } => None,
    }
}

/// The tasks a plan's text lists: a JSON list of rows, or an object whose `plan` holds them
/// beside an `explanation`. Each row needs a `step` with text and a `status` of `pending`,
/// `in_progress` (or `inProgress`) or `completed`; one row that fails, no rows or more than
/// `MAX_PLAN_TASKS` give no tasks, and so does text over `MAX_PLAN_TEXT_UNITS`. A repeated
/// field counts with its last value.
fn from_text(text: &str) -> Option<TextPlan> {
    if longer_than_utf16(text, MAX_PLAN_TEXT_UNITS)
        || !matches!(js_trim_start(text).chars().next(), Some('[' | '{'))
    {
        return None;
    }
    browser_json::read(text, |reader| {
        if reader.peek()? == ValueType::Array {
            return Ok(rows(reader)?.map(|tasks| TextPlan {
                tasks,
                explanation: None,
            }));
        }
        let mut plan = None;
        let mut explanation = None;
        reader.begin_object()?;
        while reader.has_next()? {
            match field(reader.next_name()?) {
                PlanField::Plan if reader.peek()? == ValueType::Null => {
                    reader.next_null()?;
                    plan = None;
                }
                PlanField::Plan => plan = Some(rows(reader)?),
                PlanField::Explanation if reader.peek()? == ValueType::String => {
                    explanation = Some(reader.next_string()?);
                }
                PlanField::Explanation => {
                    reader.skip_value()?;
                    explanation = None;
                }
                _ => reader.skip_value()?,
            }
        }
        reader.end_object()?;
        Ok(plan.flatten().map(|tasks| TextPlan { tasks, explanation }))
    })
    .flatten()
}

/// The tasks of one rows value, or `None` when it is not a list of 1 to `MAX_PLAN_TASKS` rows
/// that all hold a task.
fn rows(reader: &mut JsonStreamReader<&[u8]>) -> Result<Option<Vec<wire::PlanTask>>, ReaderError> {
    if reader.peek()? != ValueType::Array {
        reader.skip_value()?;
        return Ok(None);
    }
    let mut tasks = Some(Vec::new());
    let mut count = 0;
    reader.begin_array()?;
    while reader.has_next()? {
        let task = match &tasks {
            Some(_) if count < MAX_PLAN_TASKS => row(reader, count)?,
            _ => {
                reader.skip_value()?;
                None
            }
        };
        count += 1;
        match (&mut tasks, task) {
            (Some(list), Some(task)) => list.push(task),
            _ => tasks = None,
        }
    }
    reader.end_array()?;
    Ok(tasks.filter(|tasks| !tasks.is_empty()))
}

/// The task one row holds, at `index` among the rows.
fn row(
    reader: &mut JsonStreamReader<&[u8]>,
    index: usize,
) -> Result<Option<wire::PlanTask>, ReaderError> {
    if reader.peek()? != ValueType::Object {
        reader.skip_value()?;
        return Ok(None);
    }
    let mut step = None;
    let mut status = None;
    reader.begin_object()?;
    while reader.has_next()? {
        match field(reader.next_name()?) {
            PlanField::Step if reader.peek()? == ValueType::String => {
                step = Some(reader.next_string()?);
            }
            PlanField::Status if reader.peek()? == ValueType::String => {
                status = match reader.next_str()? {
                    "pending" => Some(PlanTaskStatus::Pending),
                    "in_progress" | "inProgress" => Some(PlanTaskStatus::InProgress),
                    "completed" => Some(PlanTaskStatus::Completed),
                    _ => None,
                };
            }
            PlanField::Step => {
                reader.skip_value()?;
                step = None;
            }
            PlanField::Status => {
                reader.skip_value()?;
                status = None;
            }
            _ => reader.skip_value()?,
        }
    }
    reader.end_object()?;
    Ok(match (step, status) {
        (Some(title), Some(status)) if !js_trim(&title).is_empty() => Some(wire::PlanTask {
            id: index.to_string(),
            title,
            status,
        }),
        _ => None,
    })
}

/// Which field of a plan's text a name is.
fn field(name: &str) -> PlanField {
    match name {
        "plan" => PlanField::Plan,
        "explanation" => PlanField::Explanation,
        "step" => PlanField::Step,
        "status" => PlanField::Status,
        _ => PlanField::Other,
    }
}
