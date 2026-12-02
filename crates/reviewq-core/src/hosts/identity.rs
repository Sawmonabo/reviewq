//! Private host provenance and exact registered message targets.

use reviewq_protocol::ids::{AgentSessionId, InvalidId, ReviewId, RunId, SessionKey};
use reviewq_protocol::labelled;
use reviewq_utils::fs::AbsolutePath;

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

/// The stable provider/profile/native identity established by a host adapter.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct NativeIdentity {
    provider: HostProvider,
    profile: AbsolutePath,
    native_id: AgentSessionId,
}

impl NativeIdentity {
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

/// A native identity with its verified working directory.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct NativeBinding {
    identity: NativeIdentity,
    cwd: AbsolutePath,
}

impl NativeBinding {
    pub fn new(identity: NativeIdentity, cwd: AbsolutePath) -> Self {
        Self { identity, cwd }
    }

    pub fn identity(&self) -> &NativeIdentity {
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
    binding: NativeBinding,
}

impl LeadTarget {
    pub fn new(target: SessionTarget, binding: NativeBinding) -> Self {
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

    pub fn binding(&self) -> &NativeBinding {
        &self.binding
    }
}
