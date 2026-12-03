//! Every built agent, found by its ID.

use std::sync::Arc;

use crate::providers::agents::capabilities::AgentCapabilities;
use crate::providers::agents::provider::AgentProvider;
use crate::sessions::identity::HostProvider;
use crate::{Error, Result};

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
            agents.push(RegisteredAgent { provider });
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

/// One agent as the registry holds it.
pub struct RegisteredAgent {
    pub provider: Arc<dyn AgentProvider>,
}

impl RegisteredAgent {
    fn id(&self) -> &'static str {
        self.provider.descriptor().id
    }
}
