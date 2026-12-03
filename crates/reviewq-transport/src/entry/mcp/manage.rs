//! The eight management tools: the one dispatch the MCP server runs for Codex and the Claude
//! plugin's bridge route runs for Claude, both under the agent actor, in the same turns and
//! deadlines, and within the same bound on a result.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::routing::post;
use axum::{Json, Router};
use reviewq_agents::Dispatcher;
use reviewq_agents::mcp::server::bounded;
use reviewq_agents::tools::arguments;
use reviewq_agents::tools::managing::{agents, reviews};
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::managing::{MAX_MANAGEMENT_REQUEST_BYTES, ManageRequest};
use reviewq_protocol::tools::{Tool, ToolGroup};
use rmcp::model::JsonObject;
use serde_json::Value;
use tokio::time::Instant;

use super::{operations, services, workflow};
use crate::entry::auth::Bridge;
use crate::entry::error::ApiBytes;
use crate::entry::pages::success;
use crate::entry::{ApiError, Entry};

/// Largest bridge route body: the largest MCP request body, which holds the same input, with
/// room for the tool's name.
const MAX_ROUTE_BODY_BYTES: usize = MAX_MANAGEMENT_REQUEST_BYTES + 4096;

/// The bridge route `POST /native/manage`. It requires the bridge credential and nothing else:
/// no companion proof and no linked review, since the tools reach every configured project.
pub(in crate::entry) fn routes() -> Router<Arc<Entry>> {
    Router::new().route(
        "/native/manage",
        post(route).layer(DefaultBodyLimit::max(MAX_ROUTE_BODY_BYTES)),
    )
}

/// Runs one management call for `actor`, cut off unanswered at `until`, and returns its
/// result. Fails with `InvalidRequest` for a tool that is not a management tool or an input the
/// tool cannot read, and otherwise as the tool does.
pub(super) async fn call(
    entry: &Entry,
    actor: Actor,
    tool: Tool,
    input: JsonObject,
    until: Instant,
) -> Result<Value, Error> {
    let tools = services(entry);
    let result = match tool {
        Tool::SearchReviews => reviews::list(tools, actor, arguments(input)?).await,
        Tool::GetReview => operations::get(entry, actor, arguments(input)?).await,
        Tool::GetFindings => reviews::findings(tools, actor, arguments(input)?).await,
        Tool::ReadAgentTranscript => agents::transcript(tools, actor, arguments(input)?).await,
        Tool::SendAgentMessage => operations::send(entry, actor, arguments(input)?).await,
        Tool::StartReview => agents::start(tools, actor, arguments(input)?, until).await,
        Tool::AnswerAgentQuestion => workflow::answer(entry, actor, arguments(input)?).await,
        Tool::SetThreadFollowups => agents::followups(tools, actor, arguments(input)?).await,
        Tool::SaveFinding
        | Tool::SetFindingOutcome
        | Tool::SaveSection
        | Tool::ReadDraft
        | Tool::SubmitReview
        | Tool::WaitForUser
        | Tool::TrackPosting => Err(Error::InvalidRequest),
    }?;
    Ok(result)
}

/// `{tool,input}` from the Claude plugin's bridge. Replies with the tool's result as `data`, as
/// the ledger tool routes reply, or the common error reply. The call waits for its turn and
/// runs within its deadline as an MCP call does, and its result has the same bound.
async fn route(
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
        .in_turn(tool.name(), bridge.arrived, async {
            let until = Dispatcher::cut(tool.name(), bridge.arrived);
            let result = call(&entry, Actor::agent(), tool, request.input, until).await?;
            bounded(&result)?;
            Ok(result)
        })
        .await?;
    Ok(Json(success(result, entry.committed()?)?))
}
