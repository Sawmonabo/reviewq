//! The decision routes: a review's decision and its checkpoint.

use std::sync::Arc;

use axum::extract::State;

use axum::routing::post;
use axum::{Json, Router};

use reviewq_protocol::api::decisions as dto;
use reviewq_protocol::reply::Success;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiJson, ApiPath as Path, BrowserWrite};
use crate::http::reply::{parse, success};

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/reviews/{review_id}/decisions", post(save))
        .route("/reviews/{review_id}/checkpoint", post(checkpoint))
}

async fn save(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path(review): Path<String>,
    ApiJson(request): ApiJson<dto::DecisionRequest>,
) -> Result<Json<Success<dto::DecisionResult>>, ApiError> {
    let stored = entry
        .core
        .decisions()
        .save(actor, parse(&review)?, request)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn checkpoint(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path(review): Path<String>,
    ApiJson(request): ApiJson<dto::CheckpointRequest>,
) -> Result<Json<Success<dto::DecisionResult>>, ApiError> {
    let stored = entry
        .core
        .decisions()
        .save_checkpoint(actor, parse(&review)?, request)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
