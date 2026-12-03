//! The six ledger tools for Codex clients. A Codex tool call names its caller in the request's
//! `_meta`, which Codex's own reader reads. A Claude client files through its plugin instead.

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::CallerClaim;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::tools::{self, MAX_TOOL_RESULT_BYTES, TOOLS, ToolGroup};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, RequestMetaObject, Tool};
use serde_json::Value;

use crate::entry::Entry;
use crate::entry::features::ledger;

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
/// its result as JSON text. Codex reads the caller from `meta`.
///
/// Fails as Codex's reader does when `_meta` names no thread or no call (`Forbidden`) or holds
/// a malformed thread or turn ID (`InvalidRequest`), and with `PayloadTooLarge` for a result
/// text above `MAX_TOOL_RESULT_BYTES`, the limit the Claude bridge applies too. Otherwise
/// fails as the handler does.
pub(super) async fn call(
    entry: &Entry,
    tool: tools::Tool,
    meta: RequestMetaObject,
    input: JsonObject,
) -> Result<CallToolResult, Error> {
    let caller = entry
        .codex_sessions
        .read_caller(CallerClaim::Mcp(meta.0.0))?;
    let result = ledger::call(
        entry,
        HostProvider::Codex,
        caller,
        tool,
        &Value::Object(input),
    )
    .await?;
    let text = serde_json::to_string(&result).map_err(|_| Error::Internal)?;
    if text.len() > MAX_TOOL_RESULT_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}
