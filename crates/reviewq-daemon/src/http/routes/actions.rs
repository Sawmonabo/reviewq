//! The publication action routes: the browser's read of a run's action, and the lead's
//! declare and reconcile through the bridge.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use reviewq_core::Error;
use reviewq_core::actions::{DECLARE, RECONCILE};
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_protocol::api::actions as dto;
use reviewq_protocol::reply::Success;

use crate::http::ApiState;
use crate::http::auth::Bridge;
use crate::http::error::ApiError;
use crate::http::extract::{ApiBytes, ApiPath as Path, BrowserRead};
use crate::http::reply::{parse, success};

/// Largest declare body, as the route's body limit allows.
const MAX_DECLARE_BODY_BYTES: usize = 80 * 1024;
/// Largest reconcile body, as the API's default body limit allows.
const MAX_RECONCILE_BODY_BYTES: usize = 64 * 1024;

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/runs/{run_id}/action", get(current))
        .route(
            DECLARE,
            post(declare).layer(DefaultBodyLimit::max(MAX_DECLARE_BODY_BYTES)),
        )
        .route(RECONCILE, post(reconcile))
}

async fn current(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(run): Path<String>,
) -> Result<Json<Success<Option<dto::PublicationAction>>>, ApiError> {
    let stored = entry.core.actions().current(actor, parse(&run)?).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

/// The lead's action call carries the proof its agent's plugin makes, when its agent checks
/// one; an agent without the part has its calls come from ReviewQ's own command in the lead's
/// shell.
async fn from_plugin(
    entry: &ApiState,
    headers: &HeaderMap,
    lead: &LeadTarget,
) -> Result<(), Error> {
    let providers = entry.core.providers()?;
    let agent = providers
        .agents()
        .get(lead.binding().identity().provider())?;
    if let Some(proof) = agent.provider.request_proof() {
        proof.check(lead.session_key(), headers).await?;
    }
    Ok(())
}

async fn declare(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::PublicationAction>>, ApiError> {
    let command: dto::DeclareCommand = bridge.command(&bytes, MAX_DECLARE_BODY_BYTES)?;
    let stored = entry
        .core
        .actions()
        .declare(
            async |lead: &LeadTarget| from_plugin(&entry, &headers, lead).await,
            command,
        )
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn reconcile(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<Option<dto::PublicationAction>>>, ApiError> {
    let command: dto::ReconcileCommand = bridge.command(&bytes, MAX_RECONCILE_BODY_BYTES)?;
    if let Some(stored) = entry
        .core
        .actions()
        .reconcile(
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
