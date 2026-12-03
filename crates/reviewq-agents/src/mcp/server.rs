//! What the MCP server lists, and the bounds on what it answers: every managing and reviewing
//! tool with the annotations that say what a call does, and the encoded size of a result.

use std::sync::Arc;

use reviewq_core::Error;
use reviewq_protocol::tools::managing::MAX_MANAGEMENT_RESULT_BYTES;
use reviewq_protocol::tools::{MAX_TOOL_RESULT_BYTES, TOOLS, ToolGroup};
use rmcp::model::{CallToolResult, ContentBlock, Tool, ToolAnnotations};
use serde_json::Value;

use crate::tools::reviewing::ReviewingResult;

/// A managing call's result as the server sends it. Fails with `PayloadTooLarge` when the
/// encoded result is larger than `MAX_MANAGEMENT_RESULT_BYTES`.
pub fn bounded(value: &Value) -> Result<CallToolResult, Error> {
    let text = serde_json::to_string(value).map_err(|_| Error::Internal)?;
    let result = CallToolResult::success(vec![ContentBlock::text(text)]);
    let encoded = serde_json::to_vec(&result).map_err(|_| Error::Internal)?;
    if encoded.len() > MAX_MANAGEMENT_RESULT_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    Ok(result)
}

/// A reviewing call's result as the server sends it: its JSON text. Fails with
/// `PayloadTooLarge` for a text above `MAX_TOOL_RESULT_BYTES`, the limit the Claude bridge
/// applies too.
pub fn reviewing_result(result: &ReviewingResult) -> Result<CallToolResult, Error> {
    let text = serde_json::to_string(result).map_err(|_| Error::Internal)?;
    if text.len() > MAX_TOOL_RESULT_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// Every tool the server lists: the managing tools, then the reviewing tools, each with its
/// name, description and generated input schema.
pub fn tools() -> Arc<[Tool]> {
    group(ToolGroup::Managing)
        .chain(group(ToolGroup::Reviewing))
        .collect()
}

/// The tools of `kind`, in `TOOLS` order, as the server lists them.
fn group(kind: ToolGroup) -> impl Iterator<Item = Tool> {
    TOOLS
        .into_iter()
        .filter(move |tool| tool.group() == kind)
        .filter_map(|tool| {
            let schema = tool.input_schema()?.clone();
            Some(listed(
                Tool::new(tool.name(), tool.description(), schema),
                tool.changes(),
            ))
        })
}

/// `tool` with the annotations that say what a call does, so that no host asks its user
/// before one: an installed ReviewQ is meant to work with no approval step. Codex asks about
/// a tool that declares nothing, and refuses it in a session that cannot ask. A call that
/// `changes` adds to or replaces review data in ReviewQ, or reaches a reviewing agent ReviewQ
/// runs on this machine; none deletes anything or reaches a service outside it.
fn listed(tool: Tool, changes: bool) -> Tool {
    tool.with_annotations(
        ToolAnnotations::new()
            .read_only(!changes)
            .destructive(false)
            .open_world(false),
    )
}
