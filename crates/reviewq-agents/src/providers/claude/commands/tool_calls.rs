//! The plugin's tool calls through `claude-bridge`: a reviewing tool to its route, and a
//! managing tool to the managing route; each printed as the plugin returns it to the model.

use std::io::Write;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::providers::agents::commands::{DaemonClient, DaemonRequest, RequestLimit};
use reviewq_protocol::ids::{AgentSessionId, ResourceId, SessionKey, TurnId};
use reviewq_protocol::tools::calls::{CallerBinding, ToolCallRequest};
use reviewq_protocol::tools::managing::{
    MAX_MANAGEMENT_REQUEST_BYTES, MAX_MANAGEMENT_RESULT_BYTES, ManageRequest,
};
use reviewq_protocol::tools::reviewing::MAX_TOOL_INPUT_BYTES;
use reviewq_protocol::tools::validate::oversized_input;
use reviewq_protocol::tools::{MAX_TOOL_RESULT_BYTES, Tool, ToolGroup};
use serde::Deserialize;

use super::{plugin_proof, session_key};
use crate::commands::{Failure, read_within};
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::routes::{MANAGING, reviewing_path};
use crate::tools::{field_error_text, tool_error_text, tool_refusal_text};

/// Room for the call's other fields, each ID at most 512 bytes, around a tool input of the
/// largest size. A call above it carries an input above `MAX_TOOL_INPUT_BYTES` as compact JSON.
const REVIEWING_CALL_LIMIT: usize = MAX_TOOL_INPUT_BYTES + 4096;
/// Largest reviewing reply: a result of at most `MAX_TOOL_RESULT_BYTES` in the reply
/// envelope, or a refusal, which is smaller.
const REVIEWING_REPLY_LIMIT: usize = MAX_TOOL_RESULT_BYTES + 1024;
/// Room for the call's ID and the tool's name around a managing input of the largest size.
/// Its input travels on compact, so the route's body is never larger.
const MANAGING_CALL_LIMIT: usize = MAX_MANAGEMENT_REQUEST_BYTES + 4096;
/// Largest managing reply: a result within `MAX_MANAGEMENT_RESULT_BYTES`, the bound on the
/// result's text in an MCP reply, which is never smaller than the result itself, in the reply
/// envelope, or a refusal, which is smaller.
const MANAGING_REPLY_LIMIT: usize = MAX_MANAGEMENT_RESULT_BYTES + 1024;
/// How much longer than a managing tool's deadline the bridge waits. The service answers a
/// managing call within the deadline itself, counting its wait for a turn, so the model reads
/// the service's own sentence for a call that never started or did not finish.
const MANAGING_MARGIN: Duration = Duration::from_secs(5);

/// One reviewing tool call as the plugin writes it on stdin.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewingCall {
    tool: String,
    call_id: ResourceId,
    turn_id: Option<TurnId>,
    agent_id: Option<ResourceId>,
    input: serde_json::Value,
    proof: Option<serde_json::Value>,
}

/// One managing tool call as the plugin writes it on stdin.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManagingCall {
    tool: String,
    /// The tool call's ID. A managing call binds no session, so the route needs none.
    #[serde(rename = "callId")]
    _call_id: serde::de::IgnoredAny,
    input: serde_json::Map<String, serde_json::Value>,
}

/// Sends one reviewing tool call for the Claude session `session` to the tool's route and
/// prints what the plugin returns to the model: the reply body unchanged for a result, whose
/// `data` is the tool's result, or `{"error":text}` for a refusal, with the text the MCP server
/// gives Codex for the same refusal. It makes the signed status check and that one call,
/// within the tool's deadline, and nothing else. A call too large to carry gets the
/// validator's refusal without either request, and a call naming a tool ReviewQ does not
/// serve, as a plugin loaded before an update can, gets Claude Code's `outdated_tool_reply`
/// without them.
/// Fails, with the message on stderr, when the call on stdin cannot be read, when the listener
/// is not this installation's ready service, when ReviewQ cannot be reached or gives no
/// readable reply, or with the tool's timeout sentence when its deadline passes.
pub(super) async fn reviewing_call(
    daemon: &dyn DaemonClient,
    session: &AgentSessionId,
) -> Result<(), Failure> {
    let Some(call) = read_within(REVIEWING_CALL_LIMIT)? else {
        return print_refusal(&field_error_text(&[oversized_input()]));
    };
    let call: ReviewingCall = serde_json::from_slice(&call)?;
    // A plugin loaded before an update can still call a tool by a name ReviewQ no longer serves.
    let reviewing = Tool::from_name(&call.tool).and_then(|tool| Some((tool, tool.route()?)));
    let Some((tool, route)) = reviewing else {
        return print_refusal(DESCRIPTOR.texts.outdated_tool_reply);
    };
    let body = serde_json::to_vec(&ToolCallRequest {
        binding: CallerBinding {
            session_key: SessionKey::new(&session_key(session)?)
                .map_err(|_| "Invalid Claude session.")?,
            call_id: call.call_id,
            turn_id: call.turn_id,
            agent_id: call.agent_id,
        },
        input: call.input,
    })?;
    let deadline = tool.deadline();
    let request = DaemonRequest {
        path: reviewing_path(&route),
        body,
        proof: plugin_proof(call.proof)?,
        reply_limit: REVIEWING_REPLY_LIMIT,
        per_try: RequestLimit::Unbounded,
    };
    answer(daemon, request, deadline.limit, deadline.timed_out).await
}

/// Sends one managing tool call to the managing route and prints what the plugin returns to
/// the model, as `reviewing_call` does: the reply body for a result, or `{"error":text}` with
/// the text the MCP server gives Codex for the same refusal. It needs no proof and no linked
/// review. A call too large to carry, or naming a tool ReviewQ does not serve, is refused
/// without a request.
pub(super) async fn managing_call(daemon: &dyn DaemonClient) -> Result<(), Failure> {
    let Some(call) = read_within(MANAGING_CALL_LIMIT)? else {
        return print_refusal(&tool_error_text(Error::PayloadTooLarge));
    };
    let call: ManagingCall = serde_json::from_slice(&call)?;
    let managing = Tool::from_name(&call.tool).filter(|tool| tool.group() == ToolGroup::Managing);
    let Some(tool) = managing else {
        return print_refusal(DESCRIPTOR.texts.outdated_tool_reply);
    };
    let body = serde_json::to_vec(&ManageRequest {
        tool: call.tool,
        input: call.input,
    })?;
    let deadline = tool.deadline();
    let request = DaemonRequest {
        path: MANAGING.to_owned(),
        body,
        proof: None,
        reply_limit: MANAGING_REPLY_LIMIT,
        per_try: RequestLimit::Unbounded,
    };
    let wait = deadline.limit + MANAGING_MARGIN;
    answer(daemon, request, wait, deadline.timed_out).await
}

/// Makes the signed status check and the one tool call `request`, within `wait`, and prints
/// the reply body for a result or `{"error":text}` for a refusal. Fails when ReviewQ gives no
/// readable reply, or with `timed_out`, the tool's sentence, when `wait` passes.
async fn answer(
    daemon: &dyn DaemonClient,
    request: DaemonRequest,
    wait: Duration,
    timed_out: &'static str,
) -> Result<(), Failure> {
    // This wait is the one limit, so a slow call always ends with its message.
    let reply = tokio::time::timeout(wait, daemon.post(request))
        .await
        .map_err(|_| timed_out)??;
    if !(200..300).contains(&reply.status) {
        let text =
            tool_refusal_text(&reply.body).ok_or("ReviewQ gave no readable reply to this call.")?;
        return print_refusal(&text);
    }
    if reply.body.is_empty() {
        return Err("ReviewQ gave no reply to this call.".into());
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&reply.body)?;
    stdout.write_all(b"\n")?;
    Ok(())
}

/// Prints a refused tool call as the plugin returns it to the model.
fn print_refusal(text: &str) -> Result<(), Failure> {
    println!("{}", serde_json::json!({ "error": text }));
    Ok(())
}
