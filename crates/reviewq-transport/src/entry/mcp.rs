use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_core::access::{Actor, AppError};
use reviewq_protocol::tools::deadlines::{
    ADMISSION_LIMIT, NOT_STARTED, ToolDeadline, unknown_tool_deadline,
};
use reviewq_protocol::tools::managing::{
    MAX_MANAGEMENT_REQUEST_BYTES, MAX_MANAGEMENT_RESULT_BYTES, UNKNOWN_TOOL_CODEX,
};
use reviewq_protocol::tools::{self, TOOLS, ToolGroup};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, RequestMetaObject, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use super::{ApiError, Entry};

mod gates;
mod ledger;
mod lookups;
pub(super) mod manage;
mod operations;
mod workflow;
pub(super) use gates::Gates;
pub(super) use workflow::agent_command;

/// Largest MCP request body. It is set well above the largest ledger tool input, so a call whose
/// input is too large still reaches the ledger validator and gets its field error. rmcp answers
/// a larger body with `413` before any tool code runs; the body is read under the router's
/// 30-second body timeout and only after the agent key is checked.
const MAX_REQUEST_BODY_BYTES: usize = MAX_MANAGEMENT_REQUEST_BYTES;
/// The memory MCP requests may hold at once, waiting or running. A request is charged its body
/// (its `Content-Length`, or the largest body when it names none) plus `REQUEST_COST` for what
/// it holds besides; one waits for its share before its body is read, so a request still
/// waiting for memory holds only its headers. It binds for large bodies, about 62 of the
/// largest at once; ordinary calls of a few kilobytes reach the process's open-file limit first.
const REQUEST_MEMORY: usize = 64 * 1024 * 1024;
/// What one request is charged besides its body: its task, the parsed call and its reply.
const REQUEST_COST: usize = 32 * 1024;

/// When a request reached the MCP server. A tool call's deadline runs from here, so the time
/// it waited for memory counts toward it.
#[derive(Clone, Copy)]
struct Arrived(Instant);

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

/// `tool` with the annotations that say what a call does, so that no host asks its user
/// before one: an installed ReviewQ is meant to work with no approval step. Codex asks about
/// a tool that declares nothing, and refuses it in a session that cannot ask. A call that
/// `changes` adds to or replaces review data in ReviewQ, or reaches a reviewing agent ReviewQ
/// runs on this machine; none deletes anything or reaches a service outside it.
fn listed(tool: Tool, changes: bool) -> Tool {
    tool.with_annotations(
        ToolAnnotations::new()
            .read_only(!changes)
            .destructive(false)
            .open_world(false),
    )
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
        tools: TOOLS
            .into_iter()
            .filter(|tool| tool.group() == ToolGroup::Managing)
            .filter_map(|tool| {
                let schema = tool.input_schema()?.clone();
                Some(listed(
                    Tool::new(tool.name(), tool.description(), schema),
                    tool.changes(),
                ))
            })
            .chain(ledger::tools())
            .collect(),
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
        return ApiError::from(AppError::Busy).into_response();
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
        let answered = in_turn(
            &self.entry,
            &name,
            arrived,
            self.call(request, &meta, actor, cut(&name, arrived)),
        );
        let text = tokio::select! {
            _ = cancelled.cancelled() => return Err(ErrorData::internal_error("request cancelled", None)),
            result = answered => match result {
                Ok(output) => return Ok(output.into()),
                Err(error) => super::error::tool_error_text(error),
            },
        };
        Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into())
    }
}

/// Runs `call` in its turn of the tool calls both doors share, within the deadline of the tool
/// `name` from `arrived`, so the wait for a turn counts toward it. A turn that comes as the
/// deadline passes is not taken: the call never started.
async fn in_turn<T>(
    entry: &Entry,
    name: &str,
    arrived: Instant,
    call: impl Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    let deadline = deadline_of(name);
    let until = cut(name, arrived);
    let _turn = match timeout_at(until, entry.tool_gates.enter()).await {
        Ok(turn) if Instant::now() < until => turn?,
        _ => return Err(ApiError::Unanswered(NOT_STARTED)),
    };
    timeout_at(until, call)
        .await
        .map_err(|_| ApiError::Unanswered(deadline.timed_out))?
}

/// When the tool call `name` that arrived at `arrived` is cut off unanswered.
fn cut(name: &str, arrived: Instant) -> Instant {
    arrived + deadline_of(name).limit
}

/// The time limit of the tool `name`, or the short one for a name no tool has.
fn deadline_of(name: &str) -> ToolDeadline {
    tools::Tool::from_name(name).map_or_else(unknown_tool_deadline, tools::Tool::deadline)
}

fn bounded_result(value: &Value) -> Result<CallToolResult, AppError> {
    let text = serde_json::to_string(value).map_err(|_| AppError::Internal)?;
    let result = CallToolResult::success(vec![ContentBlock::text(text)]);
    let encoded = serde_json::to_vec(&result).map_err(|_| AppError::Internal)?;
    if encoded.len() > MAX_MANAGEMENT_RESULT_BYTES {
        return Err(AppError::PayloadTooLarge);
    }
    Ok(result)
}

impl Server {
    /// Runs one tool call. A reviewing tool binds its caller from the request's `_meta`. A
    /// name the server does not list gets the sentence asking for the current tools, which a
    /// Codex session still holding an older tool list needs after an update.
    async fn call(
        &self,
        request: CallToolRequestParams,
        meta: &RequestMetaObject,
        actor: Actor,
        until: Instant,
    ) -> Result<CallToolResult, ApiError> {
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
        Ok(bounded_result(&result)?)
    }
}
