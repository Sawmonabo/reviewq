use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::access::AppError;
use reviewq_core::hosts::identity::HostProvider;
use reviewq_core::hosts::{authorize_registration, register_proven};
use reviewq_protocol::api::sessions::{
    HostProviderDto, RegisterSessionRequest, RegisteredSession, RegisteredSessionResponse,
};
use reviewq_protocol::ids::AgentSessionId;

use crate::entry::error::ApiBytes;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(in crate::entry) async fn register(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<RegisteredSessionResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    if bytes.len() > 4096 {
        return Err(AppError::PayloadTooLarge.into());
    }
    let input: RegisterSessionRequest =
        serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidRequest)?;
    let review_id = parse(input.review_id.as_str())?;
    let native: AgentSessionId = parse(input.native_id.as_str())?;
    let (revision, review) = authorize_registration(entry.store.as_ref(), actor, review_id).await?;
    let source = entry.active_source().await?;
    if source.revision != revision {
        return Err(AppError::StaleRevision.into());
    }
    let checkout = source
        .scope
        .repositories
        .iter()
        .find(|repository| repository.project == review.identity.project_id())
        .and_then(|repository| repository.checkout.as_ref())
        .map(|checkout| checkout.root.as_path().to_string_lossy().into_owned());
    let (provider, proof) = match input.provider {
        HostProviderDto::Codex => (
            HostProvider::Codex,
            entry
                .host
                .as_ref()
                .ok_or(AppError::Unavailable)?
                .prove(native.clone())
                .await?,
        ),
        HostProviderDto::Claude => (
            HostProvider::Claude,
            entry
                .claude
                .as_ref()
                .ok_or(AppError::Unavailable)?
                .inspect_lead(native.clone())
                .await?,
        ),
    };
    if proof.binding.identity().provider() != provider
        || proof.binding.identity().native_id() != &native
    {
        return Err(AppError::Conflict.into());
    }
    let registered = register_proven(entry.store.as_ref(), proof, review, revision).await?;
    if let (HostProvider::Codex, Some(host)) = (provider, &entry.host) {
        let _ = host.approve_hooks().await;
    }
    let lead = registered.value;
    Ok(Json(success(
        RegisteredSession {
            review_id: input.review_id,
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
            provider: input.provider,
            native_id: input.native_id,
            cwd: lead
                .binding()
                .cwd()
                .as_path()
                .to_string_lossy()
                .into_owned(),
            review_checkout: checkout,
        },
        registered.cursor,
    )?))
}
