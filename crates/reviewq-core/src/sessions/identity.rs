//! Private host provenance and exact registered message targets.

use reviewq_protocol::ids::{AgentSessionId, InvalidId, ReviewId, RunId, SessionKey};
use reviewq_protocol::labelled;

use crate::providers::agents::identity::{AgentBinding, SessionTarget};

labelled!(
    /// The host that issues and owns a native session.
    HostProvider {
        Codex => "codex",
        Claude => "claude",
    }
);

impl HostProvider {
    /// ReviewQ's key for this host's session `native`: the native ID, under `claude:` for a
    /// Claude session.
    pub fn session_key(self, native: &AgentSessionId) -> Result<SessionKey, InvalidId> {
        match self {
            Self::Codex => native.as_str().parse(),
            Self::Claude => format!("claude:{native}").parse(),
        }
    }
}

/// The immutable exact lead address and its verified provider binding.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LeadTarget {
    target: SessionTarget,
    binding: AgentBinding,
}

impl LeadTarget {
    pub fn new(target: SessionTarget, binding: AgentBinding) -> Self {
        Self { target, binding }
    }

    pub fn target(&self) -> &SessionTarget {
        &self.target
    }

    pub fn review_id(&self) -> &ReviewId {
        self.target.review_id()
    }

    pub fn run_id(&self) -> &RunId {
        self.target.run_id()
    }

    pub fn session_key(&self) -> &SessionKey {
        self.target.session_key()
    }

    pub fn binding(&self) -> &AgentBinding {
        &self.binding
    }
}
