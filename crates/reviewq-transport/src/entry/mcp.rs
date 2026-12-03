//! The two doors of the agent tools: `/mcp`, the MCP service the agents crate builds, mounted
//! behind the memory admission and the agent key check; and the Claude bridge's management
//! route. Both run their calls through the dispatcher.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_agents::mcp::{Arrived, MAX_REQUEST_BODY_BYTES, service};
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::deadlines::ADMISSION_LIMIT;
use reviewq_protocol::tools::managing::{MAX_MANAGEMENT_REQUEST_BYTES, ManageRequest};
use reviewq_protocol::tools::{Tool, ToolGroup};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use super::auth::Bridge;
use super::error::ApiBytes;
use super::pages::success;
use super::{ApiError, Entry};

/// Largest bridge route body: the largest MCP request body, which holds the same input, with
/// room for the tool's name.
const MAX_ROUTE_BODY_BYTES: usize = MAX_MANAGEMENT_REQUEST_BYTES + 4096;
/// The memory MCP requests may hold at once, waiting or running. A request is charged its body
/// (its `Content-Length`, or the largest body when it names none) plus `REQUEST_COST` for what
/// it holds besides; one waits for its share before its body is read, so a request still
/// waiting for memory holds only its headers. It binds for large bodies, about 62 of the
/// largest at once; ordinary calls of a few kilobytes reach the process's open-file limit first.
const REQUEST_MEMORY: usize = 64 * 1024 * 1024;
/// What one request is charged besides its body: its task, the parsed call and its reply.
const REQUEST_COST: usize = 32 * 1024;

/// The state of the `/mcp` admission: the SHA-256 verifier of the installation's agent key,
/// and the memory MCP requests may hold.
#[derive(Clone)]
struct Admission {
    verifier: [u8; 32],
    memory: Arc<Semaphore>,
}

/// Mounts `/mcp`, admitting a request only with `agent`, the SHA-256 verifier of the
/// installation's agent key.
pub(super) fn mount(entry: Arc<Entry>, agent: [u8; 32]) -> Router<Arc<Entry>> {
    let sdk = service(entry.dispatcher.clone(), entry.auth.endpoint.hosts());
    let admission = Admission {
        verifier: agent,
        memory: Arc::new(Semaphore::new(REQUEST_MEMORY)),
    };
    Router::new()
        .route_service("/mcp", sdk)
        .layer(middleware::from_fn_with_state(admission, authenticate))
}

/// The bridge route `POST /native/manage`. It requires the bridge credential and nothing else:
/// no companion proof and no linked review, since the tools reach every configured project.
pub(super) fn manage_routes() -> Router<Arc<Entry>> {
    Router::new().route(
        "/native/manage",
        post(manage).layer(DefaultBodyLimit::max(MAX_ROUTE_BODY_BYTES)),
    )
}

/// Admits one MCP request: it waits for its share of `REQUEST_MEMORY` before its body is read,
/// within `ADMISSION_LIMIT` of its arrival, the shortest tool deadline, which runs from the same
/// moment. Then it must carry exactly one `Authorization: Bearer` with the agent key, and runs
/// as the agent actor.
async fn authenticate(
    State(admission): State<Admission>,
    mut request: Request,
    next: Next,
) -> Response {
    let arrived = Arrived(Instant::now());
    let Ok(Ok(_memory)) = timeout_at(
        arrived.0 + ADMISSION_LIMIT,
        admission
            .memory
            .clone()
            .acquire_many_owned(request_cost(&request)),
    )
    .await
    else {
        return ApiError::from(Error::Busy).into_response();
    };
    let mut headers = request.headers().get_all(header::AUTHORIZATION).iter();
    let admitted = match (headers.next(), headers.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(verify_bearer)
            .is_some_and(|verifier| bool::from(verifier.ct_eq(&admission.verifier))),
        _ => false,
    };
    if !admitted {
        return challenge();
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    request.extensions_mut().insert(Actor::agent());
    request.extensions_mut().insert(arrived);
    next.run(request).await
}

/// What a request is charged of `REQUEST_MEMORY`: its body, at most the largest one, and
/// `REQUEST_COST`.
fn request_cost(request: &Request) -> u32 {
    let body = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .map_or(MAX_REQUEST_BODY_BYTES, |length| {
            length.min(MAX_REQUEST_BODY_BYTES)
        });
    u32::try_from(body + REQUEST_COST).unwrap_or(u32::MAX)
}

/// The SHA-256 verifier of the 43-character base64url key `value` presents as its bearer.
fn verify_bearer(value: &str) -> Option<[u8; 32]> {
    let (scheme, credential) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || credential.len() != 43 {
        return None;
    }
    let mut key = [0; 32];
    let written = URL_SAFE_NO_PAD.decode_slice(credential, &mut key).ok()?;
    if written != key.len() {
        return None;
    }
    Some(Sha256::digest(key).into())
}

fn challenge() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer realm=\"ReviewQ\"")],
    )
        .into_response()
}

/// `{tool,input}` from the Claude plugin's bridge. Replies with the tool's result as `data`, as
/// the ledger tool routes reply, or the common error reply. The call waits for its turn and
/// runs within its deadline as an MCP call does, and its result has the same bound.
async fn manage(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<Value>>, ApiError> {
    let request: ManageRequest = bridge.command(&bytes, MAX_ROUTE_BODY_BYTES)?;
    let tool = Tool::from_name(&request.tool)
        .filter(|tool| tool.group() == ToolGroup::Managing)
        .ok_or(Error::InvalidRequest)?;
    // The deadline runs from the request's arrival, before its body was read.
    let result = entry
        .dispatcher
        .manage(Actor::agent(), tool, request.input, bridge.arrived)
        .await?;
    Ok(Json(success(result, entry.committed()?)?))
}
