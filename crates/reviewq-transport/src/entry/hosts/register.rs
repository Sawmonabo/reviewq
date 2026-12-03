use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::sessions::Registration;
use reviewq_core::sessions::identity::HostProvider;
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
        return Err(Error::PayloadTooLarge.into());
    }
    let input: RegisterSessionRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let review_id = parse(input.review_id.as_str())?;
    let native: AgentSessionId = parse(input.agent_session_id.as_str())?;
    let provider = match input.provider {
        HostProviderDto::Codex => HostProvider::Codex,
        HostProviderDto::Claude => HostProvider::Claude,
    };
    let registered = entry
        .core
        .sessions()
        .register(actor, &entry.source, review_id, provider, native)
        .await?;
    let Registration { lead, checkout } = registered.value;
    Ok(Json(success(
        RegisteredSession {
            review_id: input.review_id,
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
            provider: input.provider,
            agent_session_id: input.agent_session_id,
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
