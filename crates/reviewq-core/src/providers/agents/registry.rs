//! What each agent registers, and every built agent, found by its ID.

use std::sync::Arc;

use crate::providers::agents::capabilities::{AgentCapabilities, Delivery};
use crate::providers::agents::commands::TerminalClaim;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::installer::AgentInstaller;
use crate::providers::agents::provider::AgentProvider;
use crate::sessions::identity::HostProvider;
use crate::{Error, Result};

/// What an agent's folder hands ReviewQ, fixed when ReviewQ is built: one list line per agent.
pub struct AgentRegistration {
    pub descriptor: &'static AgentDescriptor,
    /// The agent's steps when ReviewQ is installed, started and uninstalled.
    pub installer: &'static dyn AgentInstaller,
    /// The session this process runs in, read from the agent's own environment. `Err` carries
    /// the agent's sentence, printed as is. `None`: the agent has no such command.
    pub current_session: Option<fn() -> std::result::Result<TerminalClaim, &'static str>>,
}

/// The built agents, in list order.
pub struct AgentRegistry {
    agents: Vec<RegisteredAgent>,
}

impl AgentRegistry {
    /// Registers `providers` in list order. `Internal` when an ID is not an agent's or is
    /// given twice, so the service does not start.
    pub fn new(providers: Vec<Arc<dyn AgentProvider>>) -> Result<Self> {
        let mut agents: Vec<RegisteredAgent> = Vec::with_capacity(providers.len());
        for provider in providers {
            let id = provider.descriptor().id;
            if id.parse::<HostProvider>().is_err() || agents.iter().any(|agent| agent.id() == id) {
                return Err(Error::Internal);
            }
            agents.push(RegisteredAgent::new(provider));
        }
        Ok(Self { agents })
    }

    /// The agent with this ID; `InvalidRequest` when none is registered.
    pub fn get(&self, id: HostProvider) -> Result<&RegisteredAgent> {
        self.agents
            .iter()
            .find(|agent| agent.id() == id.as_str())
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

/// One agent as the registry holds it. The two values are set when it registers, from the
/// parts the provider supplies; no provider declares them.
pub struct RegisteredAgent {
    pub provider: Arc<dyn AgentProvider>,
    /// `Direct` when the agent fills `direct_send`, else `Polling`.
    pub delivery: Delivery,
    /// Whether the agent fills `recovery`.
    pub recovers_lost_session: bool,
}

impl RegisteredAgent {
    fn new(provider: Arc<dyn AgentProvider>) -> Self {
        let delivery = if provider.direct_send().is_some() {
            Delivery::Direct
        } else {
            Delivery::Polling
        };
        let recovers_lost_session = provider.recovery().is_some();
        Self {
            provider,
            delivery,
            recovers_lost_session,
        }
    }

    fn id(&self) -> &'static str {
        self.provider.descriptor().id
    }
}
