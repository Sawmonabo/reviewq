use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_agents::Dispatcher;
use reviewq_agents::mcp::{Arrived, MAX_REQUEST_BODY_BYTES, server};
use reviewq_agents::tools::managing::Services;
use reviewq_agents::tools::tool_error_text;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_protocol::tools::deadlines::ADMISSION_LIMIT;
use reviewq_protocol::tools::managing::UNKNOWN_TOOL_CODEX;
use reviewq_protocol::tools::{self, ToolGroup};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, RequestMetaObject, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use super::{ApiError, Entry};

mod ledger;
pub(super) mod manage;
mod operations;
mod workflow;

/// The memory MCP requests may hold at once, waiting or running. A request is charged its body
/// (its `Content-Length`, or the largest body when it names none) plus `REQUEST_COST` for what
/// it holds besides; one waits for its share before its body is read, so a request still
/// waiting for memory holds only its headers. It binds for large bodies, about 62 of the
/// largest at once; ordinary calls of a few kilobytes reach the process's open-file limit first.
const REQUEST_MEMORY: usize = 64 * 1024 * 1024;
/// What one request is charged besides its body: its task, the parsed call and its reply.
const REQUEST_COST: usize = 32 * 1024;

/// The state of the `/mcp` admission: the SHA-256 verifier of the installation's agent key,
/// and the memory MCP requests may hold.
#[derive(Clone)]
struct Admission {
    verifier: [u8; 32],
    memory: Arc<Semaphore>,
}

#[derive(Clone)]
struct Server {
    entry: Arc<Entry>,
    tools: Arc<[Tool]>,
}

/// Mounts `/mcp`, admitting a request only with `agent`, the SHA-256 verifier of the
/// installation's agent key.
pub(super) fn mount(entry: Arc<Entry>, agent: [u8; 32]) -> Router<Arc<Entry>> {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(entry.auth.endpoint.hosts())
        .enforce_origin_validation()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES);
    let application = Server {
        entry: entry.clone(),
        tools: server::tools(),
    };
    let sdk = StreamableHttpService::new(
        move || Ok(application.clone()),
        NeverSessionManager::default().into(),
        config,
    );
    let admission = Admission {
        verifier: agent,
        memory: Arc::new(Semaphore::new(REQUEST_MEMORY)),
    };
    Router::new()
        .route_service("/mcp", sdk)
        .layer(middleware::from_fn_with_state(admission, authenticate))
}

/// Admits one MCP request: it waits for its share of `REQUEST_MEMORY` before its body is read,
/// within `ADMISSION_LIMIT` of its arrival, the shortest tool deadline, which runs from the same
/// moment. Then it must carry exactly one `Authorization: Bearer` with the agent key, and runs
/// as the agent actor.
async fn authenticate(
    State(admission): State<Admission>,
    mut request: Request,
    next: Next,
) -> Response {
    let arrived = Arrived(Instant::now());
    let Ok(Ok(_memory)) = timeout_at(
        arrived.0 + ADMISSION_LIMIT,
        admission
            .memory
            .clone()
            .acquire_many_owned(request_cost(&request)),
    )
    .await
    else {
        return ApiError::from(Error::Busy).into_response();
    };
    let mut headers = request.headers().get_all(header::AUTHORIZATION).iter();
    let admitted = match (headers.next(), headers.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(verify_bearer)
            .is_some_and(|verifier| bool::from(verifier.ct_eq(&admission.verifier))),
        _ => false,
    };
    if !admitted {
        return challenge();
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    request.extensions_mut().insert(Actor::agent());
    request.extensions_mut().insert(arrived);
    next.run(request).await
}

/// What a request is charged of `REQUEST_MEMORY`: its body, at most the largest one, and
/// `REQUEST_COST`.
fn request_cost(request: &Request) -> u32 {
    let body = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .map_or(MAX_REQUEST_BODY_BYTES, |length| {
            length.min(MAX_REQUEST_BODY_BYTES)
        });
    u32::try_from(body + REQUEST_COST).unwrap_or(u32::MAX)
}

/// The SHA-256 verifier of the 43-character base64url key `value` presents as its bearer.
fn verify_bearer(value: &str) -> Option<[u8; 32]> {
    let (scheme, credential) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || credential.len() != 43 {
        return None;
    }
    let mut key = [0; 32];
    let written = URL_SAFE_NO_PAD.decode_slice(credential, &mut key).ok()?;
    if written != key.len() {
        return None;
    }
    Some(Sha256::digest(key).into())
}

/// What the managing tools read and call, from what the service holds.
fn services(entry: &Entry) -> Services<'_> {
    Services {
        core: &entry.core,
        settings: &entry.source,
        launch: &entry.launch,
        transcripts: &entry.transcripts,
        sends_allowed: entry.sends_allowed,
        browser: entry.auth.endpoint.browser(),
    }
}

fn challenge() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer realm=\"ReviewQ\"")],
    )
        .into_response()
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("reviewq", env!("CARGO_PKG_VERSION")))
    }

    /// Lists every tool: the management tools and the ledger tools.
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if request.is_some_and(|page| page.cursor.is_some()) {
            return Err(ErrorData::invalid_params("invalid tool cursor", None));
        }
        Ok(ListToolsResult::with_all_items(self.tools.to_vec()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|tool| tool.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let actor = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Actor>())
            .cloned()
            .ok_or_else(|| ErrorData::invalid_request("agent authorization required", None))?;
        let arrived = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Arrived>())
            .map_or_else(Instant::now, |arrived| arrived.0);
        let meta = context.meta;
        let cancelled = context.ct;
        let name = request.name.clone();
        let answered = self.entry.dispatcher.in_turn(
            &name,
            arrived,
            self.call(request, meta, actor, Dispatcher::cut(&name, arrived)),
        );
        let text = tokio::select! {
            _ = cancelled.cancelled() => return Err(ErrorData::internal_error("request cancelled", None)),
            result = answered => match result {
                Ok(output) => return Ok(output.into()),
                Err(error) => tool_error_text(error),
            },
        };
        Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into())
    }
}

impl Server {
    /// Runs one tool call. A reviewing tool binds its caller from the request's `_meta`. A
    /// name the server does not list gets the sentence asking for the current tools, which a
    /// Codex session still holding an older tool list needs after an update.
    async fn call(
        &self,
        request: CallToolRequestParams,
        meta: RequestMetaObject,
        actor: Actor,
        until: Instant,
    ) -> Result<CallToolResult, Error> {
        let input = request.arguments.unwrap_or_default();
        let tool = tools::Tool::from_name(&request.name);
        if let Some(tool) = tool.filter(|tool| tool.group() == ToolGroup::Reviewing) {
            return ledger::call(&self.entry, tool, meta, input).await;
        }
        let Some(tool) = tool.filter(|tool| tool.group() == ToolGroup::Managing) else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                UNKNOWN_TOOL_CODEX,
            )]));
        };
        let result = manage::call(&self.entry, actor, tool, input, until).await?;
        server::bounded(&result)
    }
}
