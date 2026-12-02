use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_protocol::api::queue as dto;

use crate::entry::error::ApiBytes;
use crate::entry::{ApiError, Entry};

pub(in crate::entry) async fn load(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(body): ApiBytes,
) -> Result<Json<dto::sprints::LoadSprintsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let query: dto::sprints::LoadSprintsRequest =
        serde_json::from_slice(&body).map_err(|_| Error::InvalidRequest)?;
    Ok(Json(
        entry
            .core
            .queue()
            .load_sprints(&entry.source, actor, query)
            .await?,
    ))
}
