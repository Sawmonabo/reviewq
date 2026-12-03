//! Who a session is, as every agent contract call names it.

use reviewq_protocol::ids::{AgentSessionId, ReviewId, RunId, SessionKey};
use reviewq_utils::fs::AbsolutePath;

use crate::sessions::identity::HostProvider;

/// The agent, the agent's home folder and the agent's own ID of one session.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AgentIdentity {
    provider: HostProvider,
    profile: AbsolutePath,
    native_id: AgentSessionId,
}

impl AgentIdentity {
    pub fn new(provider: HostProvider, profile: AbsolutePath, native_id: AgentSessionId) -> Self {
        Self {
            provider,
            profile,
            native_id,
        }
    }

    pub fn provider(&self) -> HostProvider {
        self.provider
    }

    pub fn profile(&self) -> &AbsolutePath {
        &self.profile
    }

    pub fn native_id(&self) -> &AgentSessionId {
        &self.native_id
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
