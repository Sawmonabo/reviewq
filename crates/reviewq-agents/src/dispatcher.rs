//! The one way in for an agent's tool call: a running place among the calls that run at once,
//! within the tool's deadline, and what the tools read.

use std::net::SocketAddr;
use std::sync::Arc;

use reviewq_core::actor::Actor;
use reviewq_core::{Core, Error, launch, settings, transcripts};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::deadlines::{NOT_STARTED, ToolDeadline, unknown_tool_deadline};
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use crate::mcp::server::bounded;
use crate::tools::managing::{self, Services};

/// How many tool calls run at once.
const PLACES: usize = 32;

/// The places of tool calls, which the MCP server and the Claude bridge's management route
/// share: a call waits, in arrival order, for a running place. The caller's tool deadline
/// bounds the wait. It holds what the tools read: core, and the parts the service holds beside
/// core until core holds them.
pub struct Dispatcher {
    places: Arc<Semaphore>,
    core: Core,
    settings: Arc<settings::State>,
    launch: Arc<launch::State>,
    transcripts: Arc<transcripts::State>,
    /// Whether this service may send to an agent: a message, an answer or a follow-up review.
    sends_allowed: bool,
    /// The browser's address, which every dashboard link names.
    browser: SocketAddr,
}

impl Dispatcher {
    pub fn new(
        core: Core,
        settings: Arc<settings::State>,
        launch: Arc<launch::State>,
        transcripts: Arc<transcripts::State>,
        sends_allowed: bool,
        browser: SocketAddr,
    ) -> Self {
        Self {
            places: Arc::new(Semaphore::new(PLACES)),
            core,
            settings,
            launch,
            transcripts,
            sends_allowed,
            browser,
        }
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

    /// Runs the managing tool call `tool` from the Claude bridge for `actor`: in its place and
    /// within its deadline from `arrived`, as an MCP call runs, and within the same bound on its
    /// result. Fails with `InvalidRequest` for an input the tool cannot read, with
    /// `PayloadTooLarge` for a result above the bound, and otherwise as the tool does.
    pub async fn manage(
        &self,
        actor: Actor,
        tool: Tool,
        input: Map<String, Value>,
        arrived: Instant,
    ) -> Result<Value, Error> {
        self.in_turn(tool.name(), arrived, async {
            let until = Self::cut(tool.name(), arrived);
            let result = managing::call(self.services(), actor, tool, input, until).await?;
            bounded(&result)?;
            Ok(result)
        })
        .await
    }

    /// What the managing tools read and call.
    pub(crate) fn services(&self) -> Services<'_> {
        Services {
            core: &self.core,
            settings: &self.settings,
            launch: &self.launch,
            transcripts: &self.transcripts,
            sends_allowed: self.sends_allowed,
            browser: self.browser,
        }
    }
}

/// The time limit of the tool `name`, or the short one for a name no tool has.
fn deadline_of(name: &str) -> ToolDeadline {
    Tool::from_name(name).map_or_else(unknown_tool_deadline, Tool::deadline)
}
