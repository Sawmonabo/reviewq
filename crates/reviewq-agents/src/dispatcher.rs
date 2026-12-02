//! The one way in for an agent's tool call: a running place among the calls that run at once,
//! within the tool's deadline.

use std::sync::Arc;

use reviewq_core::Error;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::deadlines::{NOT_STARTED, ToolDeadline, unknown_tool_deadline};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

/// How many tool calls run at once.
const PLACES: usize = 32;

/// The places of tool calls, which the MCP server and the Claude bridge's management route
/// share: a call waits, in arrival order, for a running place. The caller's tool deadline
/// bounds the wait.
pub struct Dispatcher {
    places: Arc<Semaphore>,
}

impl Dispatcher {
    /// When the tool call `name` that arrived at `arrived` is cut off unanswered.
    pub fn cut(name: &str, arrived: Instant) -> Instant {
        arrived + deadline_of(name).limit
    }

    /// Runs `call` in its place among the tool calls, within the deadline of the tool `name`
    /// from `arrived`, so the wait for a place counts toward it. A place that comes as the
    /// deadline passes is not taken: the call never started. A call that gets no place, or
    /// passes its deadline, fails with `Unanswered` and the tool's sentence.
    pub async fn in_turn<T>(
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
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self {
            places: Arc::new(Semaphore::new(PLACES)),
        }
    }
}

/// The time limit of the tool `name`, or the short one for a name no tool has.
fn deadline_of(name: &str) -> ToolDeadline {
    Tool::from_name(name).map_or_else(unknown_tool_deadline, Tool::deadline)
}
