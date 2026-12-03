//! The six reviewing tools for Codex clients. A Codex tool call names its caller in the
//! request's `_meta`, which Codex's own reader reads. A Claude client files through its plugin
//! instead.

use reviewq_agents::mcp::server::reviewing_result;
use reviewq_agents::tools::reviewing;
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::CallerClaim;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::tools;
use rmcp::model::{CallToolResult, JsonObject, RequestMetaObject};
use serde_json::Value;

use crate::entry::Entry;

/// Runs one reviewing tool call from Codex through the handler the Claude routes use and
/// returns its result as JSON text. Codex reads the caller from `meta`.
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
    let result = reviewing::call(
        &entry.core,
        HostProvider::Codex,
        caller,
        tool,
        &Value::Object(input),
    )
    .await?;
    reviewing_result(&result)
}
