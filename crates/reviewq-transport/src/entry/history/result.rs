use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_protocol::api::transcripts::{
    ChildResultFailure, TranscriptAvailability, TranscriptResult, TranscriptResultResponse,
};
use reviewq_protocol::ids::{RunId, SessionKey, TranscriptGeneration};
use reviewq_protocol::timestamp::Timestamp;

use super::drawing_hints::InlineDisplay;
use super::{ApiError, Entry, Path, Projection, encode_entry};
use crate::entry::pages::{parse, success};

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TranscriptResultResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let source = entry
        .core
        .transcripts()
        .session(actor.clone(), run.clone(), session.clone())
        .await?;
    let result = entry
        .file_transcripts
        .final_response(source.value.clone())
        .await?;
    let failure = match result.as_ref().and_then(|native| native.failure.as_ref()) {
        Some(failure) if source.value.parent.is_some() => {
            let report = entry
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
    if entry
        .core
        .transcripts()
        .session(actor.clone(), run.clone(), session.clone())
        .await?
        .value
        != source.value
    {
        return Err(Error::CursorExpired.into());
    }
    let projection = Projection {
        core: &entry.core,
        run: &run,
        session: &session,
        display: Some(InlineDisplay {
            entry: &entry,
            actor: &actor,
            run: &run,
            session: &session,
            font: crate::entry::diagrams::client_font(&headers),
        }),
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
                .map(|response| encode_entry(&projection, response, &result.generation, 1))
                .transpose()?,
        ),
        None => (None, TranscriptAvailability::Unavailable, None),
    };
    Ok(Json(success(
        TranscriptResult {
            run_id: run.clone(),
            session_key: session.clone(),
            generation,
            availability,
            entry: response,
            failure,
        },
        source.cursor,
    )?))
}
