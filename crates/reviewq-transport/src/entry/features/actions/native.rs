use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::sessions::identity::{HostProvider, LeadTarget};
use reviewq_protocol::api::actions as dto;
use reviewq_protocol::reply::Success;

use crate::entry::auth::Bridge;
use crate::entry::error::ApiBytes;
use crate::entry::hosts::claude::require_companion;
use crate::entry::pages::success;
use crate::entry::{ApiError, Entry};

/// Largest declare body, as the route's body limit allows.
pub(in crate::entry::features) const MAX_DECLARE_BODY_BYTES: usize = 80 * 1024;
/// Largest reconcile body, as the API's default body limit allows.
const MAX_RECONCILE_BODY_BYTES: usize = 64 * 1024;

/// A Claude lead's action call comes only from its plugin, which proves it; a Codex lead's
/// comes from ReviewQ's own command in that lead's shell.
async fn from_plugin(entry: &Entry, headers: &HeaderMap, lead: &LeadTarget) -> Result<(), Error> {
    if lead.binding().identity().provider() == HostProvider::Claude {
        require_companion(entry, headers, lead.session_key()).await?;
    }
    Ok(())
}

pub(in crate::entry::features) async fn declare(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::PublicationAction>>, ApiError> {
    let command: dto::DeclareCommand = bridge.command(&bytes, MAX_DECLARE_BODY_BYTES)?;
    let stored = entry
        .core
        .actions()
        .declare(
            &entry.source,
            entry.workflow.proof.as_ref(),
            async |lead: &LeadTarget| from_plugin(&entry, &headers, lead).await,
            command,
        )
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(in crate::entry::features) async fn reconcile(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<Option<dto::PublicationAction>>>, ApiError> {
    let command: dto::ReconcileCommand = bridge.command(&bytes, MAX_RECONCILE_BODY_BYTES)?;
    if let Some(stored) = entry
        .core
        .actions()
        .reconcile(
            &entry.source,
            entry.workflow.proof.as_ref(),
            async |lead: &LeadTarget| from_plugin(&entry, &headers, lead).await,
            command,
        )
        .await?
    {
        return Ok(Json(success(Some(stored.value), stored.cursor)?));
    }
    Ok(Json(Success {
        data: None,
        cursor: entry.head().await?,
    }))
}
