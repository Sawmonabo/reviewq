use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::api::sessions::{HostProviderDto, TerminalResponse, TerminalResult};
use reviewq_protocol::ids::{ResourceId, RunId, SessionKey};

use super::error::ApiPath as Path;
use super::pages::{parse, success};
use super::{ApiError, Entry};

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TerminalResponse>, ApiError> {
    resolve(&entry, &headers, run, session, false).await
}

pub(super) async fn open(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TerminalResponse>, ApiError> {
    resolve(&entry, &headers, run, session, true).await
}

async fn resolve(
    entry: &Entry,
    headers: &HeaderMap,
    run: String,
    session: String,
    open: bool,
) -> Result<Json<TerminalResponse>, ApiError> {
    let actor = entry.auth.browser_actor(headers, open)?;
    let found = entry
        .core
        .transcripts()
        .session(actor, parse(&run)?, parse(&session)?)
        .await?;
    let identity = found.value.binding.identity();
    let provider = match identity.provider() {
        HostProvider::Codex => HostProviderDto::Codex,
        HostProvider::Claude => HostProviderDto::Claude,
    };
    let agent_session_id =
        ResourceId::new(identity.native_id().as_str()).map_err(|_| Error::Internal)?;
    let handoff = entry.terminal.terminal(found.value, open).await?;
    Ok(Json(success(
        TerminalResult {
            run_id: RunId::new(&run).map_err(|_| Error::Internal)?,
            session_key: SessionKey::new(&session).map_err(|_| Error::Internal)?,
            provider,
            agent_session_id,
            handoff,
        },
        found.cursor,
    )?))
}
