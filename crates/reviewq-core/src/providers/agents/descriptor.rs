//! What an agent declares about itself: its ID, names, mark, home folder, texts and
//! capabilities. Each agent holds one as a constant in its own folder.

use reviewq_protocol::ids::{AgentSessionId, InvalidId, ProviderId, SessionKey};

use crate::Error;
use crate::providers::agents::capabilities::AgentCapabilities;

pub use reviewq_protocol::providers::Preselect;

/// An agent's declared data. Every value is fixed when ReviewQ is built.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentDescriptor {
    /// The stored ID, such as `codex`.
    pub id: &'static str,
    /// The display name, such as `Claude Code`.
    pub name: &'static str,
    /// The short name, such as `Claude`.
    pub short_name: &'static str,
    pub mark: AgentMark,
    /// How a person types ReviewQ's command in the agent, such as `/reviewq`.
    pub command_prefix: &'static str,
    /// The browser's choices that select this agent at first.
    pub preselected_for: &'static [Preselect],
    /// The agent's place in a sentence that names every agent.
    pub sentence_order: u8,
    /// What ReviewQ adds to the agent, such as `plugin`.
    pub add_on: &'static str,
    /// What ReviewQ's key for a session puts before the agent's session ID, if anything.
    pub session_key_prefix: Option<&'static str>,
    /// The runtime setting that names the agent's program, such as `codexCommand`.
    pub command_config_key: &'static str,
    pub home: AgentHome,
    pub texts: AgentTexts,
    pub capabilities: AgentCapabilities,
}

impl AgentDescriptor {
    /// The agent's ID as a value, as the registry keys it.
    pub fn provider_id(&self) -> Result<ProviderId, Error> {
        ProviderId::new(self.id).map_err(|_| Error::Internal)
    }

    /// Whether `id` is this agent's ID.
    pub fn owns(&self, id: &ProviderId) -> bool {
        id.as_str() == self.id
    }

    /// ReviewQ's key for the agent's session `id`: the ID, after the declared prefix when the
    /// agent declares one.
    pub fn session_key(&self, id: &AgentSessionId) -> Result<SessionKey, InvalidId> {
        match self.session_key_prefix {
            None => id.as_str().parse(),
            Some(prefix) => format!("{prefix}{id}").parse(),
        }
    }
}

/// The agent's mark, drawn by one SVG path on a 24 by 24 box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentMark {
    pub path: &'static str,
    pub stroke_width: f32,
    pub round_caps: bool,
}

/// Where the agent keeps its own files: the folder its environment variable names, or this
/// folder under the user's home.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentHome {
    pub variable: &'static str,
    pub folder: &'static str,
    /// What the installer does when the variable names a relative path: use the folder under
    /// the user's home instead, or keep it and refuse to install.
    pub relative_falls_back: bool,
}

/// The agent's whole sentences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentTexts {
    /// Raised when the agent answered in a way ReviewQ cannot use.
    pub unusable: &'static str,
    /// The first line of the agent's install report when its program is not found.
    pub install_unavailable: &'static str,
    /// What the model reads when it calls a ReviewQ tool by a name ReviewQ no longer serves.
    pub outdated_tool_reply: &'static str,
    /// The refusal of a tool call from a conversation that is not linked to a review; `{tool}`
    /// stands for the tool's name.
    pub not_linked: &'static str,
}
