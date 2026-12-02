//! The session's current plan: its last plan part and the tasks the agent keeps.

use reviewq_protocol::api::transcripts::navigation::{self as wire, PlanItem, TranscriptPlan};
use reviewq_protocol::api::transcripts::{PlanTaskStatus, TranscriptAvailability};
use reviewq_protocol::ids::{InputId, RunId, SessionKey, TranscriptGeneration, TranscriptItemId};
use reviewq_protocol::reply::Success;

use super::output::visible_part;
use super::page::VisiblePart;
use super::{State, Transcripts};
use crate::Error;
use crate::actor::Actor;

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
                    part: visible_part(self.core, &run, &session, &part)?,
                })
            })
            .transpose()?;
        Ok(Success {
            data: TranscriptPlan {
                run_id: run.clone(),
                session_key: session.clone(),
                generation: TranscriptGeneration::new(&loaded.generation)
                    .map_err(|_| Error::Internal)?,
                availability: TranscriptAvailability::Available,
                plan,
                tasks: loaded.tasks.map(|tasks| {
                    tasks
                        .into_iter()
                        .map(|task| wire::PlanTask {
                            id: task.id,
                            title: task.title,
                            status: task.status,
                        })
                        .collect()
                }),
            },
            cursor: source.cursor,
        })
    }
}
