//! The findings-ledger routes. The Claude plugin's bridge posts the six tool routes, which
//! with the MCP server call the one reviewing handler in the agents crate; Claude's hook asks
//! for the reminder here.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use reviewq_agents::tools::reviewing::{self, MAX_TOOL_BODY_BYTES, ReviewingResult};
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::CallerClaim;
use reviewq_core::reports;
use reviewq_core::sessions::HookSession;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::calls::{CompactionReply, ToolCallRequest};
use reviewq_protocol::tools::{TOOLS, Tool};

use crate::entry::auth::Bridge;
use crate::entry::error::ApiBytes;
use crate::entry::hosts::claude::require_companion;
use crate::entry::pages::success;
use crate::entry::{ApiError, Entry};

/// The six tool routes, at `Tool::route()` under `/native/ledger/`. Each requires the bridge
/// credential.
pub(in crate::entry::features) fn routes() -> Router<Arc<Entry>> {
    let router = Router::new();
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

/// Answers a host's hook after compaction with the read-back text, which is empty when
/// `session` is `None` or leads no review.
pub(in crate::entry) async fn read_back(
    entry: &Entry,
    session: Option<HookSession>,
) -> Result<CompactionReply, Error> {
    let text = match session {
        Some(session) => reports::reminder::reminder(&entry.core.reports(), session).await?,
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
