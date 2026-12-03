//! The agents ReviewQ works with, the hidden commands their hooks and plugins call, and the
//! one way in for their tool calls.

pub use dispatcher::Dispatcher;
pub use providers::{AGENT_PROVIDERS, chosen_home, default_executable, release_files};

mod commands;
mod dispatcher;
mod link;
pub mod mcp;
mod providers;
pub mod tools;
