//! Bodies of the reviewing-tool routes under `/api/v1/tools/reviewing/`. The tool routes serve an
//! agent plugin's bridge, and the gate and read-back routes serve an agent's hooks.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{ResourceId, SessionKey, TurnId};

/// The caller an agent's plugin proves for one tool call. It never travels inside `input`, and
/// no tool schema shows it to the model. An agent that calls the same tools through the MCP
/// server never sends it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallerBinding {
    /// ReviewQ's key for the agent session the plugin linked.
    pub session_key: SessionKey,
    /// The agent's tool-use ID for this call. A repeat of the same ID returns the stored result.
    pub call_id: ResourceId,
    /// The agent's turn the call runs in, when the plugin knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// The calling subagent's ID, absent when the session's own agent calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<ResourceId>,
}

/// A tool route's body: `{binding,input}`. `input` stays raw JSON so that
/// `Validators::validate` reports every refused field instead of one decode error.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRequest {
    pub binding: CallerBinding,
    pub input: Value,
}

/// The `gate` route's body, sent by an agent's `Stop` hook.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StopCheckRequest {
    /// The agent's thread the hook input's `session_id` names.
    pub thread_id: ResourceId,
    /// The agent's turn that is ending, when the hook input names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// The hook input's `stop_hook_active`: true when this stop follows a block.
    pub stop_hook_active: bool,
}

/// The `gate` reply: `{block:false}`, or `{block:true,reason}` with what the turn still owes.
/// An agent with a hook route of its own answers its `Stop` hook with the same reply.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StopCheckReply {
    pub block: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl StopCheckReply {
    /// Lets the turn end.
    pub fn allow() -> Self {
        Self {
            block: false,
            reason: None,
        }
    }

    /// Keeps the turn open with `reason`, which the host shows the model.
    pub fn block(reason: impl Into<String>) -> Self {
        Self {
            block: true,
            reason: Some(reason.into()),
        }
    }
}

/// The `readback` route's body, sent by an agent's `SessionStart` hook after the agent compacts
/// the lead's conversation.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompactionRequest {
    /// The agent's thread the hook input's `session_id` names.
    pub thread_id: ResourceId,
}

/// The `readback` reply: the rule and the draft's short list, as text for the model. An agent
/// with a hook route of its own answers its `SessionStart` hook with the same reply.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionReply {
    pub text: String,
}
