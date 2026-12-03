//! The tool routes the plugin's bridge posts: each reviewing tool, which with the MCP server
//! calls the one reviewing handler, and one managing call, which runs through the dispatcher
//! `/mcp` shares; and the read-back Claude's hook asks for after compaction.

use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::provider::{AgentSessions, CallerClaim};
use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::providers::agents::services::ReportCallbacks;
use reviewq_core::sessions::HookSession;
use reviewq_core::{Core, Error, Result};
use reviewq_protocol::tools::calls::{CompactionReply, ToolCallRequest};
use reviewq_protocol::tools::managing::ManageRequest;
use reviewq_protocol::tools::{Tool, ToolGroup};
use serde_json::value::RawValue;

use super::ClaudeRoutes;
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::provider::ClaudeSessions;
use crate::tools::reviewing;

/// A reviewing tool's route: `{binding,input}` from the plugin's bridge, which must carry the
/// module's proof for the bound session. Replies with the tool's result, or the common error
/// reply with `fieldErrors` for a refused input. A body that is not a `ToolCallRequest` is
/// `InvalidRequest`.
pub(super) async fn reviewing(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
    tool: Tool,
) -> Result<Box<RawValue>> {
    let call: ToolCallRequest = request.decode()?;
    let session = call.binding.session_key.clone();
    let caller = ClaudeSessions.read_caller(CallerClaim::Bound(call.binding))?;
    routes.proof.require(&request.headers, &session).await?;
    let result = reviewing::call(
        &routes.core,
        &DESCRIPTOR.provider_id()?,
        caller,
        tool,
        &call.input,
    )
    .await?;
    reply(&result)
}

/// The managing call: `{tool,input}` from the plugin's bridge, with no proof and no linked
/// review, since the tools reach every configured project. Replies with the tool's result as
/// `data`, as the reviewing routes reply, or the common error reply. The call waits for its
/// turn and runs within its deadline as an MCP call does, and its result has the same bound.
/// The result's text is the one the tool measured, written as it is.
pub(super) async fn managing(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let call: ManageRequest = request.decode()?;
    let tool = Tool::from_name(&call.tool)
        .filter(|tool| tool.group() == ToolGroup::Managing)
        .ok_or(Error::InvalidRequest)?;
    // The deadline runs from the request's arrival, before its body was read.
    routes
        .dispatcher
        .upgrade()
        .ok_or(Error::Unavailable)?
        .manage(Actor::agent(), tool, call.input, request.arrived)
        .await
}

/// The read-back text for a host's hook after compaction, which is empty when `session` is
/// `None` or leads no review. Claude Code shows a hook's text whole up to 10,000 characters,
/// past which it saves the text to a file and shows a preview; the reminder's byte bound stays
/// below it.
pub(super) async fn read_back(
    core: &Core,
    session: Option<HookSession>,
) -> Result<CompactionReply> {
    let text = match session {
        Some(session) => core.reminder(session).await?,
        None => None,
    };
    Ok(CompactionReply {
        text: text.unwrap_or_default(),
    })
}
