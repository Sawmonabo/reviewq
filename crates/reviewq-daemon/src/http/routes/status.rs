//! `GET /status`, the signed reply that says which service runs and whether it is ready, read
//! from memory; `GET /status/queue`, the queue's part of the status; and `GET /session`, the
//! browser's proof.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use reviewq_core::actor::Actor;
use reviewq_protocol::api::queue::QueueSync;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::reply::Success;
use serde::Serialize;

use crate::endpoint::ServiceIdentity;
use crate::http::ApiState;
use crate::http::auth::Verified;
use crate::http::error::ApiError;
use crate::http::reply::success;
use crate::startup::StartupState;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status<'a> {
    instance: &'a str,
    build: &'a str,
    browser: String,
    bridge_address: String,
    #[serde(flatten)]
    identity: &'a ServiceIdentity,
    ready: bool,
    recovery_complete: bool,
}

/// The queue's part of the status, read from the store and the active source together.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueStatus {
    settings_revision: Revision,
    configured_projects: usize,
    total_mrs: u64,
    sync: QueueSync,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowserProof {
    csrf_token: String,
}

/// Which service runs and whether it is ready, from the endpoint and the start-up state in
/// memory, with the newest committed event cursor. It reads nothing from the store, so it
/// answers whatever the store's state.
pub(crate) async fn status(
    State(entry): State<Arc<ApiState>>,
    _: Verified,
) -> Result<Response, ApiError> {
    let endpoint = entry.auth.endpoint.control();
    let startup = *entry.startup.borrow();
    let data = Status {
        instance: endpoint.instance(),
        build: env!("CARGO_PKG_VERSION"),
        browser: endpoint.browser().to_string(),
        bridge_address: endpoint.bridge_address().to_string(),
        identity: endpoint.identity(),
        ready: startup == StartupState::Operational,
        recovery_complete: startup != StartupState::Verifying,
    };
    Ok(Json(success(data, entry.committed()?)?).into_response())
}

/// The queue's part of the status: the active source, then the queue, both read again until
/// they name the same settings revision. A failure to read the store or to open the saved
/// source settings is the reply, with its own code.
pub(crate) async fn queue(
    State(entry): State<Arc<ApiState>>,
    _: Verified,
) -> Result<Json<Success<QueueStatus>>, ApiError> {
    loop {
        let active = entry.core.settings().connections().await?;
        let queue = entry
            .core
            .queue()
            .readiness(Actor::local_operator())
            .await?;
        if queue.value.settings != active.revision {
            continue;
        }
        let data = QueueStatus {
            settings_revision: queue.value.settings,
            configured_projects: queue.value.projects,
            total_mrs: queue.value.total_mrs,
            sync: reviewq_core::queue::queue_sync(
                entry.core.providers()?,
                &active,
                queue.value.sync,
            ),
        };
        return Ok(Json(success(data, queue.cursor)?));
    }
}

pub(crate) async fn browser_proof(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
) -> Result<Json<Success<BrowserProof>>, ApiError> {
    let body = BrowserProof {
        csrf_token: entry.auth.csrf(&headers)?,
    };
    Ok(Json(success(body, entry.committed()?)?))
}
