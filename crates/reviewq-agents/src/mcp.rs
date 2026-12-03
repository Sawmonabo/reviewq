//! The MCP server's own parts: the largest request it reads, when a request arrived, and what
//! it lists and answers (`server`).

use reviewq_protocol::tools::managing::MAX_MANAGEMENT_REQUEST_BYTES;
use tokio::time::Instant;

pub mod server;

/// Largest MCP request body. It is set well above the largest reviewing tool input, so a call
/// whose input is too large still reaches the reviewing validator and gets its field error.
/// rmcp answers a larger body with `413` before any tool code runs; the body is read under the
/// router's 30-second body timeout and only after the agent key is checked.
pub const MAX_REQUEST_BODY_BYTES: usize = MAX_MANAGEMENT_REQUEST_BYTES;

/// When a request reached the MCP server. A tool call's deadline runs from here, so the time
/// it waited for memory counts toward it.
#[derive(Clone, Copy)]
pub struct Arrived(pub Instant);
