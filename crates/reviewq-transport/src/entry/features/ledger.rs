//! The findings-ledger routes. The Claude plugin's bridge posts the six tool routes and the
//! Codex hooks post `gate` and `readback`; the tool routes and the MCP server call the one
//! reviewing handler in the agents crate.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use reviewq_agents::tools::reviewing::{self, MAX_TOOL_BODY_BYTES, ReviewingResult};
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::CallerClaim;
use reviewq_core::reports::{self, GateRequest};
use reviewq_core::sessions::HookSession;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::calls::{
    CompactionReply, CompactionRequest, StopCheckReply, StopCheckRequest, ToolCallRequest,
};
use reviewq_protocol::tools::{TOOLS, Tool};

use crate::entry::auth::Bridge;
use crate::entry::error::ApiBytes;
use crate::entry::hosts::claude::require_companion;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

/// Largest `gate` or `readback` body.
const MAX_HOOK_BODY_BYTES: usize = 4 * 1024;

/// The six tool routes, at `Tool::route()` under `/native/ledger/`, and the two Codex
/// hook routes. Each requires the bridge credential.
pub(in crate::entry::features) fn routes() -> Router<Arc<Entry>> {
    let router = Router::new()
        .route("/native/ledger/gate", post(gate))
        .route("/native/ledger/readback", post(read_back_route));
    let tools = TOOLS
        .into_iter()
        .filter_map(|tool| Some((tool, tool.route()?)));
    tools.fold(router, |router, (tool, route)| {
        router.route(
            &format!("/native/ledger/{route}"),
            post(
                move |State(entry): State<Arc<Entry>>,
                      bridge: Bridge,
                      headers: HeaderMap,
                      ApiBytes(bytes): ApiBytes| {
                    tool_route(entry, bridge, headers, bytes, tool)
                },
            )
            .layer(DefaultBodyLimit::max(MAX_TOOL_BODY_BYTES)),
        )
    })
}

/// Answers a host's stop hook with the gate's decision: a block with the reason the model
/// reads, or a release. A session that leads no review is released.
pub(in crate::entry) async fn answer_gate(
    entry: &Entry,
    request: GateRequest,
) -> Result<StopCheckReply, Error> {
    let reason = reports::gate(&entry.core.reports(), request).await?;
    Ok(reason.map_or_else(StopCheckReply::allow, StopCheckReply::block))
}

/// Answers a host's hook after compaction with the read-back text, which is empty when
/// `session` is `None` or leads no review.
pub(in crate::entry) async fn read_back(
    entry: &Entry,
    session: Option<HookSession>,
) -> Result<CompactionReply, Error> {
    let text = match session {
        Some(session) => reports::reminder::read_back(&entry.core.reports(), session).await?,
        None => None,
    };
    Ok(CompactionReply {
        text: text.unwrap_or_default(),
    })
}

/// A tool route: `{binding,input}` from the Claude plugin's bridge. Replies with the tool's
/// result, or the common error reply with `fieldErrors` for a refused input. A body that is
/// not a `LedgerRequest` is `InvalidRequest`.
async fn tool_route(
    entry: Arc<Entry>,
    bridge: Bridge,
    headers: HeaderMap,
    bytes: Bytes,
    tool: Tool,
) -> Result<Json<Success<ReviewingResult>>, ApiError> {
    let request: ToolCallRequest = bridge.command(&bytes, MAX_TOOL_BODY_BYTES)?;
    let session = request.binding.session_key.clone();
    let caller = entry
        .claude_sessions
        .read_caller(CallerClaim::Bound(request.binding))?;
    require_companion(&entry, &headers, &session).await?;
    let result = reviewing::call(
        &entry.core,
        HostProvider::Claude,
        caller,
        tool,
        &request.input,
    )
    .await?;
    Ok(Json(success(result, entry.committed()?)?))
}

/// `gate`: the Codex `Stop` hook asks whether the thread's turn may end.
async fn gate(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<StopCheckReply>>, ApiError> {
    let request: StopCheckRequest = bridge.command(&bytes, MAX_HOOK_BODY_BYTES)?;
    let thread = parse(request.thread_id.as_str())?;
    entry.codex_hook_reports.record(&thread);
    let request = GateRequest {
        session: HookSession::Codex(thread),
        turn: request
            .turn_id
            .map(|turn| parse(turn.as_str()))
            .transpose()?,
        stop_hook_active: request.stop_hook_active,
    };
    let reply = answer_gate(&entry, request).await?;
    Ok(Json(success(reply, entry.committed()?)?))
}

/// `readback`: the Codex `SessionStart` hook after compaction asks for the read-back.
async fn read_back_route(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<CompactionReply>>, ApiError> {
    let request: CompactionRequest = bridge.command(&bytes, MAX_HOOK_BODY_BYTES)?;
    let thread = parse(request.thread_id.as_str())?;
    entry.codex_hook_reports.record(&thread);
    let session = HookSession::Codex(thread);
    let reply = read_back(&entry, Some(session)).await?;
    Ok(Json(success(reply, entry.committed()?)?))
}
