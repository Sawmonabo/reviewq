//! `GET /status`, the signed reply that says which service runs and whether it is ready, and
//! `GET /session`, the browser's proof.

use std::sync::Arc;

use axum::Json;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::api::queue::QueueSync;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::reply::Success;
use serde::Serialize;

use crate::endpoint::ServiceIdentity;
use crate::http::ApiState;
use crate::http::auth::signed;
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

pub(crate) async fn status(
    State(entry): State<Arc<ApiState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
    let proof = entry.auth.control("GET", target, &headers, b"")?;
    let queue = entry
        .core
        .queue()
        .readiness(Actor::local_operator())
        .await?;
    let active = entry.core.settings().connections().await?;
    if queue.value.settings != active.revision {
        return signed(
            &entry,
            &proof,
            StatusCode::OK,
            Err::<Success<Status>, _>(Error::StaleRevision),
        );
    }
    let endpoint = entry.auth.endpoint.control();
    let startup = *entry.startup.borrow();
    let response = Success {
        data: Status {
            instance: endpoint.instance(),
            build: env!("CARGO_PKG_VERSION"),
            browser: endpoint.browser().to_string(),
            bridge_address: endpoint.bridge_address().to_string(),
            identity: endpoint.identity(),
            ready: startup == StartupState::Operational,
            recovery_complete: startup != StartupState::Verifying,
            settings_revision: queue.value.settings,
            configured_projects: queue.value.projects,
            total_mrs: queue.value.total_mrs,
            sync: reviewq_core::queue::queue_sync(
                entry.core.providers()?,
                &active,
                queue.value.sync,
            ),
        },
        cursor: queue.cursor,
    };
    signed(&entry, &proof, StatusCode::OK, Ok(response))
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
