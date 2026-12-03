//! The signed control routes the command line posts: a terminal decision and the reading of
//! notifications.

use std::sync::Arc;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::api::decisions as decision_dto;
use reviewq_protocol::api::notifications::{NotificationAction, StateRequest};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::endpoint::signature::ControlRequest;
use crate::http::ApiState;
use crate::http::auth::signed;
use crate::http::error::ApiError;
use crate::http::extract::ApiBytes;
use crate::http::reply::success;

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
    let stored = entry
        .core
        .decisions()
        .save_terminal(Actor::local_operator(), body)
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
