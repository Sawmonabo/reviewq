//! Who made a reviewing tool call, and the call refused as a sentence for the calling agent: one
//! tied to no review, and a lead-only call from a subagent. Each refusal becomes the call's one
//! root field error, which the agent reads and acts on in its turn.

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use rusqlite::Connection;

use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::reports::rules::may_call;
use crate::{Core, Error};

/// The agent that made a reviewing tool call, whose sentence refuses a caller tied to no
/// review.
pub(crate) struct CallingAgent {
    /// The agent's not-linked sentence from its registered descriptor, or why the registry
    /// could not give it, which is the refusal then.
    not_linked: Result<&'static str, Error>,
}

impl CallingAgent {
    pub(crate) fn new(core: &Core, provider: &ProviderId) -> Self {
        Self {
            not_linked: core
                .providers()
                .and_then(|providers| providers.agents().get(provider))
                .map(|agent| agent.descriptor().texts.not_linked),
        }
    }

    /// What a caller tied to no review does next, with the link command the user types in
    /// the agent: its descriptor's sentence, where `{tool}` stands for the tool's name.
    fn not_linked(&self, tool: Tool) -> Error {
        match &self.not_linked {
            Ok(sentence) => root(&sentence.replace("{tool}", tool.as_str())),
            Err(error) => error.clone(),
        }
    }
}

/// The caller `lookup` finds on `db`, when it may call `tool`. One check comes first: whether
/// the call comes from a subagent of a linked review, which is `find` succeeding with a child.
/// A lead-only tool called from such a subagent is refused with the subagent sentence; a caller
/// `find` ties to no review is refused with the not-linked sentence of `agent`, the calling
/// agent. Every other error of `find` is returned unchanged.
pub(crate) fn caller(
    db: &Connection,
    agent: &CallingAgent,
    lookup: &CallerLookup,
    tool: Tool,
) -> Result<ToolCaller, Error> {
    let caller = match ToolCaller::find(db, lookup) {
        Ok(caller) => caller,
        Err(Error::Forbidden) => return Err(agent.not_linked(tool)),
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
