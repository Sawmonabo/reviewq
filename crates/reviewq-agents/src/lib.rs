//! The agents ReviewQ works with, the hidden commands their hooks and plugins call, and the
//! one way in for their tool calls.

pub use dispatcher::Dispatcher;

pub mod commands;
mod dispatcher;
pub mod link;
pub mod mcp;
pub mod providers;
pub mod tools;
