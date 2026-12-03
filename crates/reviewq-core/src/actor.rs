//! Who is asking: the trusted actors that entry adapters establish, and the two checks that
//! read nothing but the actor.

use std::os::unix::ffi::OsStrExt;

use reviewq_utils::hash::update_framed;
use sha2::{Digest, Sha256};

use crate::Error;
use crate::providers::agents::identity::AgentIdentity;

/// A principal established by an entry adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Actor {
    scope: ActorScope,
}

impl Actor {
    pub fn local_operator() -> Self {
        Self {
            scope: ActorScope::LocalOperator,
        }
    }

    pub fn agent() -> Self {
        Self {
            scope: ActorScope::Agent,
        }
    }

    pub fn agent_session(identity: AgentIdentity) -> Self {
        Self {
            scope: ActorScope::AgentSession(identity),
        }
    }

    pub fn scope(&self) -> &ActorScope {
        &self.scope
    }

    /// Only the local operator may do this: `Forbidden` for anyone else.
    pub fn require_operator(&self) -> Result<(), Error> {
        if !matches!(self.scope, ActorScope::LocalOperator) {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    /// The 32-byte key stored with each receipt. An agent session's key keeps the `native`
    /// prefix, so receipts already stored still match.
    pub fn key(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        match &self.scope {
            ActorScope::LocalOperator => digest.update(b"operator"),
            ActorScope::Agent => digest.update(b"agent"),
            ActorScope::AgentSession(identity) => {
                digest.update(b"native");
                update_framed(&mut digest, identity.provider().as_str().as_bytes());
                update_framed(
                    &mut digest,
                    identity.agent_home().as_path().as_os_str().as_bytes(),
                );
                update_framed(&mut digest, identity.agent_session_id().as_str().as_bytes());
            }
        }
        digest.finalize().into()
    }
}

/// Stable authority for idempotency and scope checks. This contains no credentials.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ActorScope {
    /// The single installation operator across browser and CLI requests.
    LocalOperator,
    /// An agent host's tools, admitted by the installation's one agent key. It reaches the
    /// reviews of every configured project, never a retained review of one that is not.
    Agent,
    /// One exact provider, agent home and agent session proved by the host adapter.
    AgentSession(AgentIdentity),
}
