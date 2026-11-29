//! The eight management tools: the one dispatch the MCP server runs for Codex and the Claude
//! plugin's bridge route runs for Claude, both under the agent actor, in the same turns and
//! deadlines, and within the same bound on a result.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::routing::post;
use axum::{Json, Router};
use reviewq_app::access::{Actor, AppError};
use reviewq_protocol::Success;
use reviewq_protocol::mcp::{MAX_MANAGEMENT_REQUEST_BYTES, ManageRequest, ManagementTool};
use rmcp::model::JsonObject;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::time::Instant;

use super::{bounded_result, cut, in_turn, lookups, operations, workflow};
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
/// result. Fails with `InvalidRequest` for an input the tool cannot read, and otherwise as the
/// tool does.
pub(super) async fn call(
    entry: &Entry,
    actor: Actor,
    tool: ManagementTool,
    input: JsonObject,
    until: Instant,
) -> Result<Value, AppError> {
    let result = match tool {
        ManagementTool::SearchReviews => operations::list(entry, actor, arguments(input)?).await,
        ManagementTool::GetReview => operations::get(entry, actor, arguments(input)?).await,
        ManagementTool::GetFindings => lookups::findings(entry, actor, arguments(input)?).await,
        ManagementTool::ReadAgentTranscript => {
            operations::transcript(entry, actor, arguments(input)?).await
        }
        ManagementTool::SendAgentMessage => operations::send(entry, actor, arguments(input)?).await,
        ManagementTool::StartReview => {
            workflow::start(entry, actor, arguments(input)?, until).await
        }
        ManagementTool::AnswerAgentQuestion => {
            workflow::answer(entry, actor, arguments(input)?).await
        }
        ManagementTool::SetThreadFollowups => {
            workflow::followups(entry, actor, arguments(input)?).await
        }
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
    let tool = ManagementTool::from_name(&request.tool).ok_or(AppError::InvalidRequest)?;
    // The deadline runs from the request's arrival, before its body was read.
    let result = in_turn(&entry, tool.name(), bridge.arrived, async {
        let until = cut(tool.name(), bridge.arrived);
        let result = call(&entry, Actor::agent(), tool, request.input, until).await?;
        bounded_result(&result)?;
        Ok(result)
    })
    .await?;
    Ok(Json(success(result, *entry.commits.borrow())?))
}

fn arguments<T: DeserializeOwned>(object: JsonObject) -> Result<T, AppError> {
    serde_json::from_value(Value::Object(object)).map_err(|_| AppError::InvalidRequest)
}
