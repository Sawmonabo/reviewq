use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::events::Snapshot;
use reviewq_protocol::api::settings as dto;

use super::error::ApiBytes;
use super::pages::success;
use super::{ApiError, Entry};

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    reply(entry.core.settings().read(actor).await?)
}

pub(super) async fn test(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::VerifiedConnectionResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::TestConnection = decode(&bytes)?;
    reply(
        entry
            .core
            .settings()
            .test(actor, request, &entry.source)
            .await?,
    )
}

pub(super) async fn checkout_skills(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::CheckoutSkillsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::CheckoutSkillsRequest = decode(&bytes)?;
    reply(
        entry
            .core
            .settings()
            .checkout_skills(actor, request, &entry.source, &entry.skills)
            .await?,
    )
}

pub(super) async fn catalog(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::CatalogResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::CatalogRequest = decode(&bytes)?;
    reply(
        entry
            .core
            .settings()
            .catalog(actor, request, &entry.source)
            .await?,
    )
}

pub(super) async fn save(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::SaveSettings = decode(&bytes)?;
    let stored = entry
        .core
        .settings()
        .save(actor, request, &entry.source, &entry.skills)
        .await?;
    entry.refresh_wakeup.notify_one();
    reply(stored.view()?)
}

pub(super) async fn disconnect(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::SettingsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::Disconnect = decode(&bytes)?;
    reply(entry.core.settings().disconnect(actor, request).await?)
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}

fn reply<T>(snapshot: Snapshot<T>) -> Result<Json<reviewq_protocol::reply::Success<T>>, ApiError> {
    Ok(Json(success(snapshot.value, snapshot.cursor)?))
}
