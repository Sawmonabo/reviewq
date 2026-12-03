//! Who a session is, as every agent contract call names it.

use reviewq_protocol::ids::{AgentSessionId, ProviderId, ReviewId, RunId, SessionKey};
use reviewq_utils::fs::AbsolutePath;

/// The agent, the agent's home folder and the agent's own ID of one session.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AgentIdentity {
    provider: ProviderId,
    agent_home: AbsolutePath,
    agent_session_id: AgentSessionId,
}

impl AgentIdentity {
    pub fn new(
        provider: ProviderId,
        agent_home: AbsolutePath,
        agent_session_id: AgentSessionId,
    ) -> Self {
        Self {
            provider,
            agent_home,
            agent_session_id,
        }
    }

    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    pub fn agent_home(&self) -> &AbsolutePath {
        &self.agent_home
    }

    pub fn agent_session_id(&self) -> &AgentSessionId {
        &self.agent_session_id
    }
}

/// A session's identity with its verified working directory.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AgentBinding {
    identity: AgentIdentity,
    cwd: AbsolutePath,
}

impl AgentBinding {
    pub fn new(identity: AgentIdentity, cwd: AbsolutePath) -> Self {
        Self { identity, cwd }
    }

    pub fn identity(&self) -> &AgentIdentity {
        &self.identity
    }

    pub fn cwd(&self) -> &AbsolutePath {
        &self.cwd
    }
}

/// Exact run/session address verified under the selected review.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SessionTarget {
    review_id: ReviewId,
    run_id: RunId,
    session_key: SessionKey,
}

impl SessionTarget {
    pub fn new(review_id: ReviewId, run_id: RunId, session_key: SessionKey) -> Self {
        Self {
            review_id,
            run_id,
            session_key,
        }
    }

    pub fn review_id(&self) -> &ReviewId {
        &self.review_id
    }

    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    pub fn session_key(&self) -> &SessionKey {
        &self.session_key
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
