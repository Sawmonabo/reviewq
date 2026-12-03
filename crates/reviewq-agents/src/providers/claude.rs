//! Claude Code: what it declares, what its commands read, the questions it asks and its
//! transcript files.

use reviewq_core::providers::agents::registry::AgentRegistration;

pub mod commands;
pub mod descriptor;
pub mod questions;
pub mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    // No Claude Code command asks for the session it runs in.
    current_session: None,
};
