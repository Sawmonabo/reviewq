//! What each agent registers, and every built agent, found by its ID.

use std::sync::Arc;

use reviewq_protocol::ids::ProviderId;

use crate::providers::agents::capabilities::{AgentCapabilities, Delivery};
use crate::providers::agents::commands::{AgentCommand, TerminalClaim};
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::installer::AgentInstaller;
use crate::providers::agents::provider::AgentProvider;
use crate::providers::agents::services::{AgentRuntime, AgentServices};
use crate::{Error, Result};

/// Why an agent could not be built from what start-up found; printed as it is, and the
/// service does not start.
pub type BuildFailure = Box<dyn std::error::Error + Send + Sync>;

/// What an agent's folder hands ReviewQ, fixed when ReviewQ is built: one list line per agent.
pub struct AgentRegistration {
    pub descriptor: &'static AgentDescriptor,
    /// The agent's steps when ReviewQ is installed, started and uninstalled.
    pub installer: &'static dyn AgentInstaller,
    /// Its commands under `reviewq internal`, which its own add-ons run.
    pub hidden_commands: &'static [AgentCommand],
    /// Its commands at the top level, which a person runs.
    pub commands: &'static [AgentCommand],
    /// The steps that make the agent's own tables, run by the store after every feature's
    /// steps under the agent's ID as their owner.
    pub schema_steps: &'static [&'static str],
    /// The session this process runs in, read from the agent's own environment. `Err` carries
    /// the agent's sentence, printed as is. `None`: the agent has no such command.
    pub current_session: Option<fn() -> std::result::Result<TerminalClaim, &'static str>>,
    /// Whether this installation has the agent, from what start-up found for it. Read before
    /// core opens, since whether the service may send depends on it, and by `build`.
    pub present: fn(&AgentRuntime) -> bool,
    /// The agent as the service runs it, or as an absent agent answers when `present` is
    /// false. Fails, and the service does not start, when what start-up found cannot be used.
    pub build: fn(AgentServices) -> std::result::Result<Arc<dyn AgentProvider>, BuildFailure>,
}

/// The built agents, in list order. The one place that says which provider IDs are agents.
pub struct AgentRegistry {
    agents: Vec<RegisteredAgent>,
}

impl AgentRegistry {
    /// Registers `providers` in list order. `Internal` when an ID is not a provider ID or is
    /// given twice, so the service does not start.
    pub fn new(providers: Vec<Arc<dyn AgentProvider>>) -> Result<Self> {
        let mut agents: Vec<RegisteredAgent> = Vec::with_capacity(providers.len());
        for provider in providers {
            let id = ProviderId::new(provider.descriptor().id).map_err(|_| Error::Internal)?;
            if agents.iter().any(|agent| agent.id == id) {
                return Err(Error::Internal);
            }
            agents.push(RegisteredAgent::new(id, provider));
        }
        Ok(Self { agents })
    }

    /// The agent with this ID; `InvalidRequest` when none is registered, as for the ID of a
    /// Git hosting provider or an issue tracker.
    pub fn get(&self, id: &ProviderId) -> Result<&RegisteredAgent> {
        self.agents
            .iter()
            .find(|agent| agent.id == *id)
            .ok_or(Error::InvalidRequest)
    }

    pub fn iter(&self) -> impl Iterator<Item = &RegisteredAgent> {
        self.agents.iter()
    }

    /// The agents whose declared capabilities pass `test`, in list order.
    pub fn with(
        &self,
        test: fn(&AgentCapabilities) -> bool,
    ) -> impl Iterator<Item = &RegisteredAgent> {
        self.agents
            .iter()
            .filter(move |agent| test(&agent.provider.descriptor().capabilities))
    }
}

/// One agent as the registry holds it. `delivery` and `recovers_lost_session` are set when it
/// registers, from the parts the provider supplies; no provider declares them.
pub struct RegisteredAgent {
    /// The declared ID, checked once when the agent registers.
    pub id: ProviderId,
    pub provider: Arc<dyn AgentProvider>,
    /// `Direct` when the agent fills `direct_send`, else `Polling`.
    pub delivery: Delivery,
    /// Whether the agent fills `recovery`.
    pub recovers_lost_session: bool,
}

impl RegisteredAgent {
    /// The agent's declared data.
    pub fn descriptor(&self) -> &'static AgentDescriptor {
        self.provider.descriptor()
    }

    fn new(id: ProviderId, provider: Arc<dyn AgentProvider>) -> Self {
        let delivery = if provider.direct_send().is_some() {
            Delivery::Direct
        } else {
            Delivery::Polling
        };
        let recovers_lost_session = provider.recovery().is_some();
        Self {
            id,
            provider,
            delivery,
            recovers_lost_session,
        }
    }
}
