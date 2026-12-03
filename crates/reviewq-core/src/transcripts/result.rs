//! A session's final response, or the failure that ended its last turn.

use reviewq_protocol::api::transcripts::{
    ChildResultFailure, TranscriptAvailability, TranscriptResult, TranscriptResultResponse,
};
use reviewq_protocol::ids::{RunId, SessionKey, TranscriptGeneration, TurnId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;

use super::Transcripts;
use super::output::{InlineDisplay, Projection, encode_item};
use super::page::VisibleItem;
use crate::Error;
use crate::actor::Actor;

pub struct FinalResponse {
    pub generation: String,
    pub entry: Option<VisibleItem>,
    pub failure: Option<TerminalFailure>,
}

pub struct TerminalFailure {
    pub turn: TurnId,
    pub completed_at_ms: i64,
}

impl Transcripts<'_> {
    /// The session's final response from the agent's file and, for a child whose last turn
    /// failed, whether the lead published a report after it.
    pub async fn result(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        display: Option<&dyn InlineDisplay>,
    ) -> Result<TranscriptResultResponse, Error> {
        let source = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let result = self.files().final_response(source.value.clone()).await?;
        let failure = match result
            .as_ref()
            .and_then(|response| response.failure.as_ref())
        {
            Some(failure) if source.value.parent.is_some() => {
                let report = self
                    .core
                    .reports()
                    .read_version(actor.clone(), run.clone(), None, false)
                    .await?;
                let completed_at = Timestamp::from_unix_milliseconds(failure.completed_at_ms)
                    .ok_or(Error::Internal)?;
                Some(ChildResultFailure {
                    turn_id: failure.turn.clone(),
                    followed_by_lead_report: report
                        .value
                        .report
                        .is_some_and(|report| report.published_at > completed_at),
                    completed_at,
                })
            }
            _ => None,
        };
        if self
            .session(actor.clone(), run.clone(), session.clone())
            .await?
            .value
            != source.value
        {
            return Err(Error::CursorExpired);
        }
        let projection = Projection {
            core: self.core,
            format: self
                .files()
                .format(source.value.binding.identity().provider())?,
            run: &run,
            session: &session,
            display,
        };
        let (generation, availability, response) = match result {
            Some(result) => (
                Some(
                    TranscriptGeneration::new(result.generation.as_str())
                        .map_err(|_| Error::Internal)?,
                ),
                TranscriptAvailability::Available,
                result
                    .entry
                    .as_ref()
                    .map(|response| encode_item(&projection, response, &result.generation, 1))
                    .transpose()?,
            ),
            None => (None, TranscriptAvailability::Unavailable, None),
        };
        Ok(Success {
            data: TranscriptResult {
                run_id: run.clone(),
                session_key: session.clone(),
                generation,
                availability,
                entry: response,
                failure,
            },
            cursor: source.cursor,
        })
    }
}
