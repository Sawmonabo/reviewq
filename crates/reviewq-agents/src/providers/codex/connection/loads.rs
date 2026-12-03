//! The one way ReviewQ loads a Codex conversation: a new one for a launch, or a saved one a
//! delivery resumes. Codex 0.172 opens a new MCP connection to ReviewQ in every conversation
//! it loads, as `thread/start` and a `thread/resume` of one not loaded both build a new
//! session (`thread_manager.start_thread`, then `install_initial_mcp_runtime`), so each load
//! holds one of `PLACES` from its request until Codex reported how ReviewQ's tools started.
//! WSL was measured to refuse the eleventh brand-new IPv4 loopback connection made in one
//! instant, and Codex's handshake retries count too, so loads never open more than `PLACES`
//! at once whatever starts them.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::launch::LaunchProgress;
use reviewq_core::sessions::FollowupResume;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use super::tool_startups::Tools;
use super::{CallError, Connection, Effect, rpc_result};

/// How many conversations load at once.
const PLACES: usize = 8;

/// How long a load waits for Codex to report ReviewQ's tools starting, from its reply. Codex
/// reports `starting` as it opens the session's MCP servers, well before this.
const QUIET: Duration = Duration::from_secs(5);

/// How long a load waits for Codex to report how ReviewQ's tools started, from its reply.
/// Codex 0.172 gives an MCP server 30 seconds to start, the `DEFAULT_STARTUP_TIMEOUT` of
/// `codex-rs/codex-mcp/src/rmcp_client.rs`, ReviewQ's plugin sets no `startup_timeout_sec`,
/// and Codex reports the server failed once that passes; the rest is for the report to come.
const TOOLS_LIMIT: Duration = Duration::from_secs(35);

/// The longest a resumed conversation whose tools failed is held back from deliveries while
/// Codex still shows it loaded. Codex unloads a conversation no connection subscribes to after
/// its `thread_unload_delay`, which the owner can set longer, and keeps one loaded while the
/// owner's own Codex has it open; only a load starts its MCP servers again. Past this the hold
/// ends with one line in the journal, so a conversation kept loaded elsewhere is not held
/// forever.
const HELD_AT_MOST: Duration = Duration::from_secs(30 * 60);

/// How long letting go of a conversation may wait to be written.
const LET_GO_LIMIT: Duration = Duration::from_secs(5);

pub(super) struct Loads {
    places: Semaphore,
    /// Resumed conversations whose tools failed, with when they were let go, until Codex is
    /// seen to have unloaded them or a later resume brought their tools.
    left: Mutex<HashMap<String, Instant>>,
}

impl Default for Loads {
    fn default() -> Self {
        Self {
            places: Semaphore::new(PLACES),
            left: Mutex::default(),
        }
    }
}

impl Connection {
    /// Starts a launch's new conversation with `params`. The place is waited for without a
    /// deadline: the launch already waited its turn in the line of launches, and each load
    /// ahead holds its place only through steps that end by their own bounds. An overloaded or
    /// draining daemon ran nothing, so its refusal is `BeforeSend` and the launch is started
    /// again from the line.
    pub(in crate::providers::codex) async fn start_thread<T: DeserializeOwned>(
        &self,
        params: Value,
        progress: LaunchProgress,
    ) -> Result<(T, Tools), CallError> {
        self.load(
            "thread/start",
            params,
            None,
            Some(Effect::Launch(progress)),
            None,
            true,
        )
        .await
    }

    /// Resumes the saved conversation `thread`, checked against `followup` when a follow-up
    /// resumes it, all of it by `by`: the wait for a place and the write, then the wait for its
    /// tools, which leaves room to let it go. A conversation whose tools failed, or did not
    /// finish starting by then, is let go and held back from deliveries until Codex unloaded
    /// it, and the resume fails `Unavailable`, so the delivery is tried again later.
    pub(in crate::providers::codex) async fn resume_thread<T: DeserializeOwned>(
        &self,
        thread: &str,
        followup: Option<FollowupResume>,
        by: Instant,
    ) -> Result<T, Error> {
        let params = json!({"threadId":thread,"excludeTurns":true});
        let effect = followup.map(Effect::FollowupResume);
        let (resumed, tools) = self
            .load(
                "thread/resume",
                params,
                Some(thread),
                effect,
                Some(by - LET_GO_LIMIT),
                false,
            )
            .await
            .map_err(CallError::app)?;
        if !matches!(tools, Tools::Failed(_))
            && let Ok(mut left) = self.loads.left.lock()
        {
            left.remove(thread);
        }
        match tools {
            Tools::Ready => {}
            Tools::Unreported(reason) => eprintln!(
                "Codex reported nothing of ReviewQ's tools in resumed conversation {thread} ({reason}); it is used as it is."
            ),
            Tools::Failed(reason) => {
                eprintln!(
                    "ReviewQ's tools did not connect in resumed conversation {thread} ({reason}); it is let go and the delivery tried again later."
                );
                if let Ok(mut left) = self.loads.left.lock() {
                    left.insert(thread.to_owned(), Instant::now());
                }
                self.let_go(thread).await;
                return Err(Error::Unavailable);
            }
        }
        Ok(resumed)
    }

    /// Whether `thread`, which Codex just showed `loaded` or not, was resumed with its tools
    /// failed and is still loaded so: a delivery then waits until Codex unloaded it and it can
    /// be resumed again. Seen unloaded, it is held no more.
    pub(in crate::providers::codex) fn held_without_tools(
        &self,
        thread: &str,
        loaded: bool,
    ) -> bool {
        let Ok(mut left) = self.loads.left.lock() else {
            return false;
        };
        let Some(at) = left.get(thread) else {
            return false;
        };
        if loaded && at.elapsed() < HELD_AT_MOST {
            return true;
        }
        if loaded {
            eprintln!(
                "Conversation {thread} is still loaded without ReviewQ's tools after {} minutes; deliveries go to it again.",
                HELD_AT_MOST.as_secs() / 60
            );
        }
        left.remove(thread);
        false
    }

    /// Lets go of the conversation `thread`: once no connection subscribes to it, Codex
    /// unloads it after its unload delay. A plain request, since it changes nothing saved,
    /// written within `LET_GO_LIMIT` so it never holds a launch or delivery for long.
    pub(in crate::providers::codex) async fn let_go(&self, thread: &str) {
        let params = json!({"threadId":thread});
        let write_by = Some(Instant::now() + LET_GO_LIMIT);
        let _ = self
            .round_trip("thread/unsubscribe", params, None, write_by)
            .await;
    }

    /// Sends `method`, which loads a conversation, holding a place until Codex reported how
    /// ReviewQ's tools started in it, and returns the reply with that report. `known` is the
    /// conversation when the request names it. With `by`, the wait for a place, the write and
    /// the wait for the report all end then; without one, the place is waited for however long
    /// that takes and the write by its default. With `passing`, a refusal of an overloaded or
    /// draining daemon is `BeforeSend`.
    async fn load<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        known: Option<&str>,
        effect: Option<Effect>,
        by: Option<Instant>,
        passing: bool,
    ) -> Result<(T, Tools), CallError> {
        let place = match by {
            Some(by) => timeout_at(by, self.loads.places.acquire())
                .await
                .map_err(|_| CallError::BeforeSend(Error::Busy))?,
            None => self.loads.places.acquire().await,
        };
        let _place = place.map_err(|_| CallError::BeforeSend(Error::Unavailable))?;
        if let (Some(thread), Some(session)) = (known, self.served()) {
            session.tools.forget(thread);
        }
        let (frame, session) = self.round_trip(method, params, effect, by).await?;
        let replied = Instant::now();
        if let Some(error) = super::frame::passing_error(&frame).filter(|_| passing) {
            return Err(CallError::BeforeSend(error));
        }
        let value = rpc_result(frame).map_err(CallError::Remote)?;
        let thread = value
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or(CallError::Uncertain)?
            .to_owned();
        let tools = session
            .tools
            .connected(
                &thread,
                replied + QUIET,
                by.map_or(replied + TOOLS_LIMIT, |by| by.min(replied + TOOLS_LIMIT)),
            )
            .await;
        let value = serde_json::from_value(value).map_err(|_| CallError::Uncertain)?;
        Ok((value, tools))
    }
}
