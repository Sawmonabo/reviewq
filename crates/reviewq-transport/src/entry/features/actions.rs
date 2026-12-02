mod native;

pub(super) use native::{MAX_DECLARE_BODY_BYTES, declare, reconcile};

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::access::AppError;
use reviewq_core::actions as app;
use reviewq_protocol::api::actions as dto;
use reviewq_protocol::ids::{ResourceId, TranscriptItemId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;

use crate::entry::error::ApiPath as Path;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(super) async fn current(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
) -> Result<Json<Success<Option<dto::PublicationAction>>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry.store.read_action(actor, parse(&run)?).await?;
    Ok(Json(success(
        stored.value.map(project).transpose()?,
        stored.cursor,
    )?))
}

pub(in crate::entry) fn project(value: app::Action) -> Result<dto::PublicationAction, AppError> {
    let time = |value| Timestamp::from_unix_milliseconds(value).ok_or(AppError::Internal);
    let targets = value
        .targets
        .into_iter()
        .map(|target| {
            Ok::<_, AppError>(dto::Target {
                body_sha256: target.body_sha256.clone(),
                discussion_id: target.discussion_id.map(resource).transpose()?,
                evidence: match target.evidence {
                    app::Evidence::Unknown => dto::Evidence::Unknown,
                    app::Evidence::Absent => dto::Evidence::Absent,
                    app::Evidence::Confirmed => dto::Evidence::Confirmed,
                },
                note_id: target.note_id.map(resource).transpose()?,
                observed_at: target.observed_at_ms.map(time).transpose()?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(dto::PublicationAction {
        action_id: resource(value.id.as_str())?,
        run_id: value.run.clone(),
        request_entry_id: value
            .request_entry
            .map(|id| TranscriptItemId::new(id.as_str()).map_err(|_| AppError::Internal))
            .transpose()?,
        turn_id: value.turn,
        call_id: value.call_id.map(resource).transpose()?,
        reviewed_sha: value.reviewed_sha,
        authority_verified: value.authority_verified,
        revision: value.revision,
        intent: match value.intent {
            app::Intent::Comments => dto::Intent::Comments,
            app::Intent::Approval => dto::Intent::Approval,
            app::Intent::Both => dto::Intent::Both,
            app::Intent::Cancel => dto::Intent::Cancel,
        },
        state: match value.state {
            app::State::Working => dto::ActionState::Working,
            app::State::Checking => dto::ActionState::Checking,
            app::State::Completed => dto::ActionState::Completed,
            app::State::RetryWait => dto::ActionState::RetryWait,
            app::State::NeedsInput => dto::ActionState::NeedsInput,
            app::State::Cancelled => dto::ActionState::Cancelled,
        },
        targets,
        approval: match value.approval {
            app::Approval::NotRequested => dto::Approval::NotRequested,
            app::Approval::Unknown => dto::Approval::Unknown,
            app::Approval::Absent => dto::Approval::Absent,
            app::Approval::Confirmed => dto::Approval::Confirmed,
        },
        approval_observed_at: value.approval_observed_at_ms.map(time).transpose()?,
        checked_at: value.checked_at_ms.map(time).transpose()?,
        attempts: value.attempts,
        pending_submission_id: value.pending_submission,
        last_executed_submission_id: value.last_executed_submission,
        last_executed_turn_id: value.last_executed_turn,
        next_check_at: value.next_check_at_ms.map(time).transpose()?,
        reason: value.reason,
    })
}

fn resource(value: impl AsRef<str>) -> Result<ResourceId, AppError> {
    ResourceId::new(value.as_ref()).map_err(|_| AppError::Internal)
}
