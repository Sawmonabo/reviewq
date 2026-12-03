use std::sync::Arc;

use axum::Json;
use axum::extract::State;

use reviewq_core::events::Snapshot;
use reviewq_protocol::api::settings as dto;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiJson, BrowserRead, BrowserWrite};
use crate::http::reply::success;

pub(crate) async fn read(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    reply(entry.core.settings().read(actor).await?)
}

pub(crate) async fn test(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::TestConnection>,
) -> Result<Json<dto::VerifiedConnectionResponse>, ApiError> {
    reply(entry.core.settings().test(actor, request).await?)
}

pub(crate) async fn checkout_skills(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::CheckoutSkillsRequest>,
) -> Result<Json<dto::CheckoutSkillsResponse>, ApiError> {
    reply(
        entry
            .core
            .settings()
            .checkout_skills(actor, request)
            .await?,
    )
}

pub(crate) async fn catalog(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::CatalogRequest>,
) -> Result<Json<dto::CatalogResponse>, ApiError> {
    reply(entry.core.settings().catalog(actor, request).await?)
}

pub(crate) async fn save(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::SaveSettings>,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    let stored = entry.core.settings().save(actor, request).await?;
    entry.refresh_wakeup.notify_one();
    reply(stored.view()?)
}

pub(crate) async fn disconnect(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::Disconnect>,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    reply(entry.core.settings().disconnect(actor, request).await?)
}

fn reply<T>(snapshot: Snapshot<T>) -> Result<Json<reviewq_protocol::reply::Success<T>>, ApiError> {
    Ok(Json(success(snapshot.value, snapshot.cursor)?))
}
