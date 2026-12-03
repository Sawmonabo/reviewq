//! The notification routes: the inbox, one notification and the change of their state.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};

use axum::routing::{get, post};
use axum::{Json, Router};

use reviewq_protocol::api::notifications as dto;
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{
    ApiJson, ApiPath as Path, ApiQuery as Query, BrowserRead, BrowserWrite,
};
use crate::http::reply::success;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxQuery {
    #[serde(default)]
    view: dto::InboxView,
    limit: Option<u16>,
    cursor: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/notifications", get(list))
        .route("/notifications/{id}", get(detail))
        .route(
            "/notifications/state",
            post(update).layer(DefaultBodyLimit::max(2_100_000)),
        )
}

async fn detail(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(id): Path<String>,
) -> Result<Json<Success<dto::NotificationDetail>>, ApiError> {
    let stored = entry.core.notifications().item(actor, &id).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn list(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Query(query): Query<InboxQuery>,
) -> Result<Json<Success<dto::NotificationPage>>, ApiError> {
    let stored = entry
        .core
        .notifications()
        .inbox(actor, query.view, query.limit, query.cursor)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn update(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::StateRequest>,
) -> Result<Json<Success<dto::StateResult>>, ApiError> {
    let stored = entry.core.notifications().update(actor, request).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
