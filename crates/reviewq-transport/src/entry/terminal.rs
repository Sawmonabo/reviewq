use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::sessions::TerminalResponse;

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
        .sessions()
        .terminal(actor, parse(&run)?, parse(&session)?, open)
        .await?;
    Ok(Json(success(found.value, found.cursor)?))
}
