//! Who made a Claude Code tool call: the plugin proves the linked session and names the calling
//! subagent, and the session ties the call to the Claude run it leads.

use std::sync::Arc;

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::{AgentSessions, CallerClaim, CallerLookup};
use reviewq_core::sessions::identity::{HostProvider, LeadTarget};
use reviewq_core::sessions::run_lead;
use reviewq_protocol::ids::{AgentSessionId, SessionKey};
use rusqlite::Connection;

/// Claude Code's sessions as its tool calls name them. It holds nothing, so tool calls are read
/// whether or not Claude Code is set up here.
pub struct ClaudeSessions;

impl AgentSessions for ClaudeSessions {
    /// Reads the binding the plugin posted. Claude Code files only through its plugin, so an
    /// MCP claim names no caller of its and is `Forbidden`.
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup, Error> {
        let CallerClaim::Bound(binding) = claim else {
            return Err(Error::Forbidden);
        };
        let session = binding.session_key;
        let subagent = binding
            .agent_id
            .map(|agent| agent.as_str().parse())
            .transpose()
            .map_err(|_| Error::InvalidRequest)?;
        Ok(CallerLookup {
            call_id: binding.call_id.as_str().to_owned(),
            turn: binding.turn_id,
            find: Arc::new(move |db| find(db, &session, subagent.as_ref())),
        })
    }
}

/// The Claude run whose registered lead session is `session`, and the calling subagent when
/// the plugin names one; every subagent calls through the lead's session. `Forbidden` when the
/// session leads no Claude run.
fn find(
    db: &Connection,
    session: &SessionKey,
    subagent: Option<&AgentSessionId>,
) -> Result<(LeadTarget, Option<AgentSessionId>), Error> {
    let lead = match run_lead(db, session) {
        Ok(lead) => lead,
        Err(Error::NotFound) => return Err(Error::Forbidden),
        Err(error) => return Err(error),
    };
    if lead.binding().identity().provider() != HostProvider::Claude {
        return Err(Error::Forbidden);
    }
    Ok((lead, subagent.cloned()))
}
