use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_protocol::api::decisions as dto;
use reviewq_protocol::reply::Success;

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
    let stored = entry
        .core
        .decisions()
        .save(&entry.source, actor, parse(&review)?, request)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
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
    let stored = entry
        .core
        .decisions()
        .save_checkpoint(&entry.source, actor, parse(&review)?, request)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
