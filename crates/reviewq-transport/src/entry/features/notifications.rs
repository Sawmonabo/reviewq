use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_protocol::api::notifications as dto;
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::entry::error::{ApiBytes, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::success;
use crate::entry::{ApiError, Entry};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InboxQuery {
    #[serde(default)]
    view: dto::InboxView,
    limit: Option<u16>,
    cursor: Option<String>,
}

pub(super) async fn detail(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Success<dto::NotificationDetail>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry.core.notifications().item(actor, &id).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(super) async fn list(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Query(query): Query<InboxQuery>,
) -> Result<Json<Success<dto::NotificationPage>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry
        .core
        .notifications()
        .inbox(actor, query.view, query.limit, query.cursor)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(super) async fn update(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::StateResult>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::StateRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let stored = entry.core.notifications().update(actor, request).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
