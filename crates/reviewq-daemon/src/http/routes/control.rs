//! The signed control routes the command line posts: a terminal decision and the reading of
//! notifications.

use std::sync::Arc;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::decisions::{DecisionRequest, TerminalDecision, project_result};
use reviewq_core::queue::resolve::{self as targets, ResolvedReview};
use reviewq_protocol::api::decisions as decision_dto;
use reviewq_protocol::api::notifications::{NotificationAction, StateRequest};
use reviewq_protocol::ids::{GitSha, ResourceId, SubmissionId};
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::endpoint::signature::ControlRequest;
use crate::http::ApiState;
use crate::http::auth::signed;
use crate::http::error::ApiError;
use crate::http::extract::ApiBytes;
use crate::http::reply::{parse, success};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    ids: Vec<ResourceId>,
}

pub(crate) async fn review(
    State(entry): State<Arc<ApiState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Response, ApiError> {
    let proof = authenticate(&entry, &uri, &headers, &bytes)?;
    let result = decide(&entry, &bytes).await;
    signed(&entry, &proof, StatusCode::OK, result)
}

async fn decide(
    entry: &ApiState,
    bytes: &[u8],
) -> Result<Success<decision_dto::DecisionResult>, Error> {
    let body: decision_dto::TerminalDecision =
        serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)?;
    if body.target.is_empty()
        || body.target.len() > 2048
        || body.target.chars().any(char::is_control)
    {
        return Err(Error::InvalidRequest);
    }
    let actor = Actor::local_operator();
    let submission: SubmissionId = parse(body.submission_id.as_str())?;
    let source_sha: GitSha = parse(body.source_sha.as_str())?;
    let disposition = body.disposition;
    if let Some(previous) = entry
        .core
        .decisions()
        .terminal_decision_replay(
            actor.clone(),
            TerminalDecision {
                target: body.target.clone(),
                submission: submission.clone(),
                source_sha: source_sha.clone(),
                disposition,
            },
        )
        .await?
    {
        return success(project_result(previous.value)?, previous.cursor);
    }
    let review = match targets::resolve(&entry.core, &actor, &body.target).await? {
        ResolvedReview::Review(id, _) => id,
        ResolvedReview::Alternatives(_) => return Err(Error::Conflict),
    };
    let snapshot = entry
        .core
        .queue()
        .read_review(actor.clone(), review.clone(), None, 1)
        .await?;
    let stored = entry
        .core
        .decisions()
        .execute(
            actor,
            DecisionRequest {
                review,
                submission,
                source_sha,
                disposition: Some(disposition),
                checkpoint_id: None,
                terminal_target: Some(body.target),
                expected_revision: snapshot.value.item.decision.revision,
                expected_settings: snapshot.value.settings_revision,
            },
        )
        .await?;
    success(stored.value, stored.cursor)
}

pub(crate) async fn ack(
    State(entry): State<Arc<ApiState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Response, ApiError> {
    let proof = authenticate(&entry, &uri, &headers, &bytes)?;
    let result = async {
        let body: Ack = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
        let request = StateRequest {
            action: NotificationAction::Read,
            ids: body.ids,
        };
        let changed = entry
            .core
            .notifications()
            .update(Actor::local_operator(), request)
            .await?;
        success(changed.value, changed.cursor)
    }
    .await;
    signed(&entry, &proof, StatusCode::OK, result)
}

fn authenticate<'a>(
    entry: &ApiState,
    uri: &'a Uri,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<ControlRequest<'a>, Error> {
    let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
    entry.auth.control("POST", target, headers, bytes)
}
