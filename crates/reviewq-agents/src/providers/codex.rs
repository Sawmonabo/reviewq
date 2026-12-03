//! Codex: what it declares, its commands and routes, the questions it asks and its transcript
//! files.

use reviewq_core::providers::agents::registry::AgentRegistration;

pub mod commands;
pub mod descriptor;
pub mod questions;
pub mod routes;
pub mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    current_session: Some(commands::current_session),
};
