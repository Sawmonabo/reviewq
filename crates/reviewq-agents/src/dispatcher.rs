//! The one way in for an agent's tool call: a running place among the calls that run at once,
//! within the tool's deadline, and what the tools read.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use futures_util::future::BoxFuture;
use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::services::ToolDispatch;
use reviewq_core::{Core, Error};
use reviewq_protocol::tools::deadlines::{NOT_STARTED, ToolDeadline, unknown_tool_deadline};
use reviewq_protocol::tools::validate::Validators;
use reviewq_protocol::tools::{Tool, ToolNames};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use crate::mcp::server;
use crate::tools::managing::{self, Services};

/// How many tool calls run at once.
const PLACES: usize = 32;

/// The places of tool calls, which the MCP server and the Claude bridge's management route
/// share: a call waits, in arrival order, for a running place. The caller's tool deadline
/// bounds the wait. It holds what the tools read beside the call itself.
pub struct Dispatcher {
    places: Arc<Semaphore>,
    core: Core,
    /// The browser's address, which every dashboard link names.
    browser: SocketAddr,
    /// What start-up made from the provider names once the providers were installed.
    prepared: OnceLock<Prepared>,
}

impl Dispatcher {
    pub fn new(core: Core, browser: SocketAddr) -> Self {
        Self {
            places: Arc::new(Semaphore::new(PLACES)),
            core,
            browser,
            prepared: OnceLock::new(),
        }
    }

    /// Compiles the reviewing inputs' validators and writes the MCP server's tool list with
    /// `names`, which core holds. Called once at start-up, after the providers are installed and
    /// before the first tool call; a second call is `Internal`.
    pub fn prepare(&self, names: &ToolNames) -> Result<(), Error> {
        self.prepared
            .set(Prepared {
                validators: Validators::new(names),
                tools: server::tools(names),
            })
            .map_err(|_| Error::Internal)
    }

    /// What `prepare` made; `Unavailable` before it ran.
    pub(crate) fn prepared(&self) -> Result<&Prepared, Error> {
        self.prepared.get().ok_or(Error::Unavailable)
    }

    /// When the tool call `name` that arrived at `arrived` is cut off unanswered.
    pub(crate) fn cut(name: &str, arrived: Instant) -> Instant {
        arrived + deadline_of(name).limit
    }

    /// Runs `call` in its place among the tool calls, within the deadline of the tool `name`
    /// from `arrived`, so the wait for a place counts toward it. A place that comes as the
    /// deadline passes is not taken: the call never started. A call that gets no place, or
    /// passes its deadline, fails with `Unanswered` and the tool's sentence.
    pub(crate) async fn in_turn<T>(
        &self,
        name: &str,
        arrived: Instant,
        call: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let deadline = deadline_of(name);
        let until = Self::cut(name, arrived);
        let _place = match timeout_at(until, self.places.clone().acquire_owned()).await {
            Ok(place) if Instant::now() < until => place.map_err(|_| Error::Unavailable)?,
            _ => return Err(Error::Unanswered(NOT_STARTED)),
        };
        timeout_at(until, call)
            .await
            .map_err(|_| Error::Unanswered(deadline.timed_out))?
    }

    /// What the managing tools read and call; `Unavailable` before start-up gave core the
    /// provider names.
    pub(crate) fn services(&self) -> Result<Services<'_>, Error> {
        Ok(Services {
            core: &self.core,
            names: self.core.tool_names()?,
            browser: self.browser,
        })
    }

    /// Core, which every tool call reads.
    pub(crate) fn core(&self) -> &Core {
        &self.core
    }
}

/// What the tools need that is made once from the provider names: the reviewing inputs'
/// validators and the tools the MCP server lists.
pub(crate) struct Prepared {
    pub(crate) validators: Validators,
    pub(crate) tools: Arc<[rmcp::model::Tool]>,
}

impl ToolDispatch for Dispatcher {
    /// Runs the managing tool call `tool` from the Claude bridge for `actor`: in its place and
    /// within its deadline from `arrived`, as an MCP call runs, and within the same bound on its
    /// result. Returns the result's JSON text, encoded and measured once. Fails with
    /// `InvalidRequest` for an input the tool cannot read, with `PayloadTooLarge` for a result
    /// above the bound, and otherwise as the tool does.
    fn manage(
        &self,
        actor: Actor,
        tool: Tool,
        input: Map<String, Value>,
        arrived: Instant,
    ) -> BoxFuture<'_, Result<Box<RawValue>, Error>> {
        Box::pin(self.in_turn(tool.name(), arrived, async move {
            let until = Self::cut(tool.name(), arrived);
            managing::call(self.services()?, actor, tool, input, until).await
        }))
    }

    fn validators(&self) -> Result<&Validators, Error> {
        Ok(&self.prepared()?.validators)
    }
}

/// The time limit of the tool `name`, or the short one for a name no tool has.
fn deadline_of(name: &str) -> ToolDeadline {
    Tool::from_name(name).map_or_else(unknown_tool_deadline, Tool::deadline)
}
