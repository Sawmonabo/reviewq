use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::events::Snapshot;
use reviewq_core::settings::{self as app, workspace};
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
    use reviewq_core::hosts::identity::HostProvider;
    use reviewq_protocol::api::sessions::HostProviderDto;

    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::CheckoutSkillsRequest = decode(&bytes)?;
    let expected = request.expected_revision;
    let provider = match request.provider {
        HostProviderDto::Codex => HostProvider::Codex,
        HostProviderDto::Claude => HostProvider::Claude,
    };
    let reader = entry.skills.reader(provider)?;
    let checkout = workspace::path(request.checkout)?;
    let project = request
        .project_id
        .get()
        .try_into()
        .map_err(|_| Error::InvalidRequest)?;
    let settings = entry.core.settings();
    let saved = settings.read_credentials(actor.clone()).await?;
    let input = app::draft(
        dto::Provider::Gitlab,
        dto::ConnectionDraft::Gitlab(request.gitlab),
        request.token,
    )?;
    let gitlab = app::verify_connection(&entry.source, &saved.value, expected, input).await?;
    settings.revision_snapshot(actor.clone(), expected).await?;
    let verified = entry
        .source
        .verify_draft_checkout(&gitlab, project, checkout)
        .await?;
    let skills = reader.skills(verified.root.clone()).await?;
    if skills.len() > 256 {
        return Err(Error::PayloadTooLarge.into());
    }
    let current = settings.revision_snapshot(actor, expected).await?;
    Ok(Json(success(
        dto::CheckoutSkills {
            settings_revision: request.expected_revision,
            project_id: request.project_id,
            checkout: verified
                .root
                .as_path()
                .to_str()
                .ok_or(Error::Internal)?
                .to_owned(),
            provider: request.provider,
            skills: skills
                .into_iter()
                .map(|option| workspace::skill(option.skill))
                .collect::<Result<_, _>>()?,
        },
        current.cursor,
    )?))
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
