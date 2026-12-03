//! The MCP server's handler: what it lists, how it runs a call, and the bounds on what it
//! answers: every managing and reviewing tool with the annotations that say what a call does,
//! and the encoded size of a result.

use std::io;
use std::sync::Arc;

use http::request::Parts;
use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::capabilities::ToolTransport;
use reviewq_core::providers::agents::provider::CallerClaim;
use reviewq_core::providers::agents::registry::RegisteredAgent;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::{Core, Error};
use reviewq_protocol::tools::managing::MAX_MANAGEMENT_RESULT_BYTES;
use reviewq_protocol::tools::{self, MAX_TOOL_RESULT_BYTES, TOOLS, ToolGroup, ToolNames};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, RequestMetaObject, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::time::Instant;

use crate::Dispatcher;
use crate::mcp::Arrived;
use crate::tools::reviewing::{self, ReviewingResult};
use crate::tools::{managing, tool_error_text};

/// The MCP handler: the dispatcher every call runs through, which holds the tools it lists.
#[derive(Clone)]
pub struct Server {
    dispatcher: Arc<Dispatcher>,
}

impl Server {
    pub(crate) fn new(dispatcher: Arc<Dispatcher>) -> Self {
        Self { dispatcher }
    }

    /// Runs one tool call. A reviewing tool binds its caller from the request's `_meta`. A
    /// name the server does not list gets the sentence asking for the current tools of the
    /// agent that reaches its tools here, which a session still holding an older tool list
    /// needs after an update. A managing tool's text, measured once, is sent as it is.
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
            return self.review(tool, meta, input).await;
        }
        let Some(tool) = tool.filter(|tool| tool.group() == ToolGroup::Managing) else {
            let agent = mcp_agent(self.dispatcher.core())?.provider.descriptor();
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                agent.texts.outdated_tool_reply,
            )]));
        };
        let text = managing::call(self.dispatcher.services()?, actor, tool, input, until).await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            String::from(Box::<str>::from(text)),
        )]))
    }

    /// Runs one reviewing tool call from the agent that reaches its tools here, through the
    /// handler the Claude routes use, and returns its result as JSON text. The agent reads the
    /// caller from `meta`.
    ///
    /// Fails as the agent's reader does (Codex's: `Forbidden` when `_meta` names no thread or
    /// no call, `InvalidRequest` for a malformed thread or turn ID), and with
    /// `PayloadTooLarge` for a result text above `MAX_TOOL_RESULT_BYTES`, the limit the Claude
    /// bridge applies too. Otherwise fails as the handler does.
    async fn review(
        &self,
        tool: tools::Tool,
        meta: RequestMetaObject,
        input: JsonObject,
    ) -> Result<CallToolResult, Error> {
        let core = self.dispatcher.core();
        let agent = mcp_agent(core)?;
        let provider = agent
            .provider
            .descriptor()
            .id
            .parse::<HostProvider>()
            .map_err(|_| Error::Internal)?;
        let caller = agent
            .provider
            .sessions()
            .read_caller(CallerClaim::Mcp(meta.0.0))?;
        let result = reviewing::call(core, provider, caller, tool, &Value::Object(input)).await?;
        reviewing_result(&result)
    }
}

/// The agent whose tools reach ReviewQ through this server: the first in list order that
/// declares it. `InvalidRequest` when none does, as for an agent the registry does not hold.
fn mcp_agent(core: &Core) -> Result<&RegisteredAgent, Error> {
    core.providers()?
        .agents()
        .with(|capabilities| capabilities.tools_reached_by == ToolTransport::Mcp)
        .next()
        .ok_or(Error::InvalidRequest)
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("reviewq", env!("CARGO_PKG_VERSION")))
    }

    /// Lists every tool: the managing tools and the reviewing tools.
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if request.is_some_and(|page| page.cursor.is_some()) {
            return Err(ErrorData::invalid_params("Invalid tool cursor.", None));
        }
        let tools = self
            .dispatcher
            .tools()
            .map_err(|error| ErrorData::internal_error(tool_error_text(error), None))?;
        Ok(ListToolsResult::with_all_items(tools.to_vec()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.dispatcher
            .tools()
            .ok()?
            .iter()
            .find(|tool| tool.name == name)
            .cloned()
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
            .ok_or_else(|| ErrorData::invalid_request("Agent authorization required.", None))?;
        let arrived = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Arrived>())
            .map_or_else(Instant::now, |arrived| arrived.0);
        let meta = context.meta;
        let cancelled = context.ct;
        let name = request.name.clone();
        let answered = self.dispatcher.in_turn(
            &name,
            arrived,
            self.call(request, meta, actor, Dispatcher::cut(&name, arrived)),
        );
        let text = tokio::select! {
            _ = cancelled.cancelled() => return Err(ErrorData::internal_error("Request cancelled.", None)),
            result = answered => match result {
                Ok(output) => return Ok(output.into()),
                Err(error) => tool_error_text(error),
            },
        };
        Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into())
    }
}

/// Counts the bytes written to it.
#[derive(Default)]
struct ByteCount(usize);

impl io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether a managing call's result holding `text` is at most `MAX_MANAGEMENT_RESULT_BYTES`
/// once the server encodes it: the encoded result with an empty text, and the bytes `text`
/// takes as a JSON string, counted without being written anywhere.
pub(crate) fn fits(text: &RawValue) -> Result<bool, Error> {
    let empty = CallToolResult::success(vec![ContentBlock::text(String::new())]);
    let mut size = ByteCount::default();
    serde_json::to_writer(&mut size, &empty).map_err(|_| Error::Internal)?;
    serde_json::to_writer(&mut size, text.get()).map_err(|_| Error::Internal)?;
    // The empty text's two quotes are counted again with the text's own.
    Ok(size.0.saturating_sub(2) <= MAX_MANAGEMENT_RESULT_BYTES)
}

/// Every tool the server lists with `names`: the managing tools, then the reviewing tools,
/// each with its name, description and generated input schema.
pub(crate) fn tools(names: &ToolNames) -> Arc<[Tool]> {
    group(ToolGroup::Managing, names)
        .chain(group(ToolGroup::Reviewing, names))
        .collect()
}

/// The tools of `kind`, in `TOOLS` order, as the server lists them.
fn group(kind: ToolGroup, names: &ToolNames) -> impl Iterator<Item = Tool> {
    TOOLS
        .into_iter()
        .filter(move |tool| tool.group() == kind)
        .filter_map(|tool| {
            let schema = tool.input_schema(names)?;
            Some(listed(
                Tool::new(tool.name(), tool.description(names), schema),
                tool.changes(),
            ))
        })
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

/// A reviewing call's result as the server sends it: its JSON text. Fails with
/// `PayloadTooLarge` for a text above `MAX_TOOL_RESULT_BYTES`, the limit the Claude bridge
/// applies too.
fn reviewing_result(result: &ReviewingResult) -> Result<CallToolResult, Error> {
    let text = serde_json::to_string(result).map_err(|_| Error::Internal)?;
    if text.len() > MAX_TOOL_RESULT_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}
