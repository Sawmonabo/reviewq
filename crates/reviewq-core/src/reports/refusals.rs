//! Who made a reviewing tool call, and the call refused as a sentence for the calling agent: one
//! tied to no review, and a lead-only call from a subagent. Each refusal becomes the call's one
//! root field error, which the agent reads and acts on in its turn.

use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use rusqlite::Connection;

use crate::Error;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::reports::rules::may_call;
use crate::sessions::identity::HostProvider;

/// Claude Code's refusal of a reviewing call from a conversation tied to no review; `{tool}`
/// stands for the tool's name. Claude Code's descriptor carries it as its `not_linked` text.
pub const CLAUDE_NOT_LINKED: &str = "This conversation is not linked to a ReviewQ review, so ReviewQ did nothing with this call. Ask the user to link it by running /reviewq <merge request or ticket> in this conversation, then call {tool} again.";
/// Codex's refusal of a reviewing call from a conversation tied to no review; `{tool}` stands
/// for the tool's name. Codex's descriptor carries it as its `not_linked` text.
pub const CODEX_NOT_LINKED: &str = "ReviewQ cannot tie this conversation to a review: it is not linked to one, and it is not a subagent of a linked lead that ReviewQ knows, so ReviewQ did nothing with this call. If this is the lead's conversation, ask the user to link it by running $reviewq <merge request or ticket> in it, then call {tool} again. If you are a subagent, report what you found to the lead agent instead.";

/// The caller `lookup` finds on `db`, when it may call `tool`. One check comes first: whether
/// the call comes from a subagent of a linked review, which is `find` succeeding with a child.
/// A lead-only tool called from such a subagent is refused with the subagent sentence; a caller
/// `find` ties to no review is refused with the not-linked sentence of `provider`, the calling
/// agent. Every other error of `find` is returned unchanged.
pub(crate) fn caller(
    db: &Connection,
    provider: HostProvider,
    lookup: &CallerLookup,
    tool: Tool,
) -> Result<ToolCaller, Error> {
    let caller = match ToolCaller::find(db, lookup) {
        Ok(caller) => caller,
        Err(Error::Forbidden) => return Err(root(&not_linked(provider, tool))),
        Err(error) => return Err(error),
    };
    // The lead may call every tool, so a refused caller here is a subagent.
    if may_call(tool, caller.role()) {
        return Ok(caller);
    }
    Err(root(&format!(
        "Only the review's lead agent can call {}, and this call comes from a subagent. Report what you found to the lead agent instead; you can still save findings and sections with {}, {} and {}.",
        tool.as_str(),
        Tool::SaveFinding.as_str(),
        Tool::SetFindingOutcome.as_str(),
        Tool::SaveSection.as_str()
    )))
}

/// A root field error with `message`, for a refusal the caller words itself.
pub(super) fn root(message: &str) -> Error {
    Error::InvalidFields(vec![FieldError::new("", message)])
}

/// What a caller tied to no review does next, with the link command the user types in that
/// agent.
fn not_linked(provider: HostProvider, tool: Tool) -> String {
    let sentence = match provider {
        HostProvider::Claude => CLAUDE_NOT_LINKED,
        HostProvider::Codex => CODEX_NOT_LINKED,
    };
    sentence.replace("{tool}", tool.as_str())
}
