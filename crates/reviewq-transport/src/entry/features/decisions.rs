use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::decisions::{
    Decision, DecisionRequest, DecisionResult, Disposition, execute_decision,
};
use reviewq_core::events::Snapshot;
use reviewq_protocol::api::decisions as dto;
use reviewq_protocol::ids::CheckpointId;
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;

use crate::entry::error::{ApiBytes, ApiPath as Path};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(super) async fn save(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::DecisionResult>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::DecisionRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let disposition = domain_disposition(request.disposition);
    respond(
        &entry,
        actor,
        DecisionRequest {
            review: parse(&review)?,
            submission: parse(request.submission_id.as_str())?,
            expected_revision: request.expected_revision,
            expected_settings: request.expected_settings_revision,
            source_sha: parse(request.source_sha.as_str())?,
            checkpoint_id: request.checkpoint_id.map(|id| id.as_str().to_owned()),
            disposition: Some(disposition),
            terminal_target: None,
        },
    )
    .await
}

pub(super) async fn checkpoint(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::DecisionResult>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::CheckpointRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    respond(
        &entry,
        actor,
        DecisionRequest {
            review: parse(&review)?,
            submission: parse(request.submission_id.as_str())?,
            expected_revision: request.expected_revision,
            expected_settings: request.expected_settings_revision,
            source_sha: parse(request.source_sha.as_str())?,
            checkpoint_id: Some(request.checkpoint_id.as_str().to_owned()),
            disposition: None,
            terminal_target: None,
        },
    )
    .await
}

async fn respond(
    entry: &Entry,
    actor: Actor,
    request: DecisionRequest,
) -> Result<Json<Success<dto::DecisionResult>>, ApiError> {
    Ok(Json(project_result(execute(entry, actor, request).await?)?))
}

pub(in crate::entry) async fn execute(
    entry: &Entry,
    actor: Actor,
    request: DecisionRequest,
) -> Result<Snapshot<DecisionResult>, Error> {
    let source = entry.source.current().await?.reader;
    execute_decision(
        entry.store.as_ref(),
        source
            .as_ref()
            .map(|connection| connection.reviews.as_ref()),
        &entry.checkpoints,
        actor,
        request,
    )
    .await
}

pub(in crate::entry) fn project_result(
    stored: Snapshot<DecisionResult>,
) -> Result<Success<dto::DecisionResult>, Error> {
    let result = stored.value;
    let data = dto::DecisionResult {
        review_id: result.review.clone(),
        decision_revision: result.decision.revision,
        decision: project(&result.decision)?,
        checkpoint_id: result
            .checkpoint_id
            .map(|value| CheckpointId::new(&value).map_err(|_| Error::Internal))
            .transpose()?,
    };
    success(data, stored.cursor)
}

pub(in crate::entry) fn domain_disposition(value: dto::Disposition) -> Disposition {
    match value {
        dto::Disposition::Reviewed => Disposition::Reviewed,
        dto::Disposition::WaitingAuthor => Disposition::WaitingAuthor,
        dto::Disposition::NeedsReview => Disposition::NeedsReview,
    }
}

pub(in crate::entry) fn project(value: &Decision) -> Result<dto::DecisionView, Error> {
    Ok(dto::DecisionView {
        disposition: value.disposition.map(project_disposition),
        reviewed_sha: value.reviewed_sha.clone(),
        reviewed_at: value
            .reviewed_at_ms
            .map(|time| Timestamp::from_unix_milliseconds(time).ok_or(Error::Internal))
            .transpose()?,
    })
}

pub(in crate::entry) fn project_disposition(value: Disposition) -> dto::Disposition {
    match value {
        Disposition::Reviewed => dto::Disposition::Reviewed,
        Disposition::WaitingAuthor => dto::Disposition::WaitingAuthor,
        Disposition::NeedsReview => dto::Disposition::NeedsReview,
    }
}

pub(in crate::entry) fn project_attention(
    frontier: &reviewq_core::decisions::Frontier,
) -> Result<dto::Attention, Error> {
    use reviewq_core::decisions::ObservedAttention;
    use reviewq_protocol::ids::{ResourceId, RunId};

    let resource = |value: &str| ResourceId::new(value).map_err(|_| Error::Internal);
    let run = |value: &str| RunId::new(value).map_err(|_| Error::Internal);
    let occurrence = |event: &ObservedAttention| -> Result<dto::ObservedAttention, Error> {
        Ok(dto::ObservedAttention {
            event_id: resource(event.id.as_str())?,
            kind: event.kind.to_string(),
            label: event.label.clone(),
        })
    };
    let source = frontier
        .source
        .iter()
        .map(occurrence)
        .collect::<Result<_, _>>()?;
    let reports = frontier
        .reports
        .iter()
        .map(|report| {
            Ok::<_, Error>(dto::ReportAttention {
                run_id: run(report.run.as_str())?,
                receipt_id: resource(report.receipt.as_str())?,
                attention_receipt_id: resource(report.attention.as_str())?,
            })
        })
        .collect::<Result<_, _>>()?;
    let sessions = frontier
        .sessions
        .iter()
        .map(|session| {
            Ok::<_, Error>(dto::SessionAttention {
                run_id: run(session.run.as_str())?,
                session_key: session.session.clone(),
                event: occurrence(&session.event)?,
            })
        })
        .collect::<Result<_, _>>()?;
    let followups = frontier
        .followups
        .iter()
        .map(|followup| {
            Ok::<_, Error>(dto::FollowupAttention {
                run_id: run(followup.run.as_str())?,
                batch_id: resource(&followup.batch_id)?,
                receipt_id: followup
                    .receipt
                    .as_ref()
                    .map(|id| resource(id.as_str()))
                    .transpose()?,
                completed_at: Timestamp::from_unix_milliseconds(followup.completed_at_ms)
                    .ok_or(Error::Internal)?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(dto::Attention {
        source,
        reports,
        sessions,
        followups,
    })
}
