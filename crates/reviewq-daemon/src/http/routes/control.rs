//! The signed control routes the command line posts: a terminal decision and the reading of
//! notifications. The signing layer verifies each request and signs its reply.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::api::decisions as decision_dto;
use reviewq_protocol::api::notifications::{NotificationAction, StateRequest, StateResult};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::http::ApiState;
use crate::http::auth::Verified;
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
    _: Verified,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<decision_dto::TerminalOutcome>>, ApiError> {
    let body: decision_dto::TerminalDecision =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let stored = entry
        .core
        .decisions()
        .save_terminal(Actor::local_operator(), body)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(crate) async fn ack(
    State(entry): State<Arc<ApiState>>,
    _: Verified,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<StateResult>>, ApiError> {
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
    Ok(Json(success(changed.value, changed.cursor)?))
}
