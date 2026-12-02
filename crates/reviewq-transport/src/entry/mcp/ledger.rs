//! The six ledger tools for Codex clients. A Codex tool call names its thread and call in the
//! request's `_meta`, as Codex's `mcp_tool_call.rs` writes them, and its turn and parent thread
//! in the turn metadata object under `x-codex-turn-metadata`. A Claude client files through
//! its plugin instead.

use std::str::FromStr;

use reviewq_core::access::AppError;
use reviewq_core::ledger::{CallBinding, HostSession};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::tools::{self, MAX_LEDGER_RESULT_BYTES, TOOLS, ToolGroup};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, RequestMetaObject, Tool};
use serde_json::Value;

use crate::entry::features::ledger;
use crate::entry::{ApiError, Entry};

/// `_meta` key of the calling Codex thread.
const THREAD_ID: &str = "threadId";
/// `_meta` key of Codex's ID for this tool call.
const CALL_ID: &str = "callId";
/// `_meta` key of the turn metadata object.
const TURN_METADATA: &str = "x-codex-turn-metadata";
/// Turn metadata key of the turn the call runs in.
const TURN_ID: &str = "turn_id";
/// Turn metadata key of the thread that spawned a subagent's thread.
const PARENT_THREAD_ID: &str = "parent_thread_id";

/// The six tools as the MCP server lists them: name, description and generated input schema.
pub(super) fn tools() -> impl Iterator<Item = Tool> {
    TOOLS
        .into_iter()
        .filter(|tool| tool.group() == ToolGroup::Reviewing)
        .filter_map(|tool| {
            let schema = tool.input_schema()?.clone();
            Some(super::listed(
                Tool::new(tool.name(), tool.description(), schema),
                tool.changes(),
            ))
        })
}

/// Runs one ledger tool call from Codex through the handler the Claude routes use and returns
/// its result as JSON text. The caller is the thread `_meta` names, with its parent thread from
/// the turn metadata when present.
///
/// Fails with `Forbidden` when `_meta` names no thread or no call, because such a call cannot
/// be attributed, with `InvalidRequest` for a malformed thread or turn ID, and with
/// `PayloadTooLarge` for a result text above `MAX_LEDGER_RESULT_BYTES`, the limit the Claude
/// bridge applies too. Otherwise fails as the handler does.
pub(super) async fn call(
    entry: &Entry,
    tool: tools::Tool,
    meta: &RequestMetaObject,
    input: JsonObject,
) -> Result<CallToolResult, ApiError> {
    let binding = binding(meta)?;
    let result = ledger::call(entry, binding, tool, &Value::Object(input)).await?;
    let text = serde_json::to_string(&result).map_err(|_| AppError::Internal)?;
    if text.len() > MAX_LEDGER_RESULT_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn binding(meta: &RequestMetaObject) -> Result<CallBinding, AppError> {
    let thread = meta
        .get(THREAD_ID)
        .and_then(Value::as_str)
        .ok_or(AppError::Forbidden)?;
    let call_id = meta
        .get(CALL_ID)
        .and_then(Value::as_str)
        .and_then(|id| ResourceId::new(id).ok())
        .ok_or(AppError::Forbidden)?;
    let turn_metadata = meta.get(TURN_METADATA).and_then(Value::as_object);
    Ok(CallBinding {
        session: HostSession::Codex {
            thread: thread.parse().map_err(|_| AppError::InvalidRequest)?,
            parent: turn_field(turn_metadata, PARENT_THREAD_ID)?,
        },
        call_id: call_id.as_str().to_owned(),
        turn: turn_field(turn_metadata, TURN_ID)?,
    })
}

/// A string field of the turn metadata, parsed; `None` when the metadata or the field is
/// absent.
fn turn_field<T: FromStr>(metadata: Option<&JsonObject>, key: &str) -> Result<Option<T>, AppError> {
    metadata
        .and_then(|metadata| metadata.get(key))
        .and_then(Value::as_str)
        .map(|value| value.parse().map_err(|_| AppError::InvalidRequest))
        .transpose()
}
