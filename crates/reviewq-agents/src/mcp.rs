//! The MCP server: the largest request it reads, when a request arrived, and the service the
//! HTTP server mounts at `/mcp`, whose handler lists and answers the tools (`server`).

use std::sync::Arc;

use reviewq_protocol::tools::managing::MAX_MANAGEMENT_REQUEST_BYTES;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::time::Instant;

use crate::Dispatcher;
use crate::mcp::server::Server;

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

/// The MCP service, answering only for `allowed_hosts`, with no sessions and JSON replies. The
/// HTTP server mounts it behind its sign-in check, which puts the agent actor and `Arrived` on
/// each request it admits; tool calls run through `dispatcher`.
pub fn service(
    dispatcher: Arc<Dispatcher>,
    allowed_hosts: Vec<String>,
) -> StreamableHttpService<Server, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts)
        .enforce_origin_validation()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES);
    let application = Server::new(dispatcher);
    StreamableHttpService::new(
        move || Ok(application.clone()),
        NeverSessionManager::default().into(),
        config,
    )
}
