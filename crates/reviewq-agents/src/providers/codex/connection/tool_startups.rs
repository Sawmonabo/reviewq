//! What one daemon session reports of starting ReviewQ's own MCP server in its conversations.
//! Codex 0.172 starts a conversation's MCP servers whenever it loads one, for `thread/start`
//! and for a `thread/resume` of a conversation not loaded, and sends each server's state, as
//! `mcpServer/startupStatus/updated` with the conversation's `threadId`, to the connections
//! subscribed to it, the one that loaded it among them: `starting`, then `ready`, `failed` or
//! `cancelled`. That subscription is made before the reply that names the conversation is
//! written, so a state can come before the reply: every state is kept, for a while, until a
//! load reads it. States are kept only for the session that reported them, because a
//! conversation's subscription ends with the session.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};

use crate::providers::codex::MCP_SERVER;

/// How long a state is kept unread. A load reads its conversation's state within its own
/// wait after its reply, which is shorter, so an older state is never needed; one of a
/// conversation no load waits for, such as one the owner's own Codex loaded, goes then.
const KEEP: Duration = Duration::from_secs(120);

/// How many states are kept at most, so a burst of conversations cannot grow the record.
const LIMIT: usize = 256;

/// Codex's error for a failed start, cut to this many characters for the journal.
const ERROR_LIMIT: usize = 300;

#[derive(Default)]
pub(in crate::providers::codex) struct ToolStartups {
    /// The last state of each conversation, with when it came.
    seen: Mutex<HashMap<String, (Instant, Seen)>>,
    /// Changed at each state, and set once the session ends.
    ended: watch::Sender<bool>,
}

impl ToolStartups {
    /// Keeps the state `frame` reports, when it is a state of ReviewQ's server.
    pub(super) fn frame(&self, frame: &Value) {
        if frame.get("method").and_then(Value::as_str) != Some("mcpServer/startupStatus/updated") {
            return;
        }
        let params = &frame["params"];
        let (Some(MCP_SERVER), Some(thread)) = (
            params.get("name").and_then(Value::as_str),
            params.get("threadId").and_then(Value::as_str),
        ) else {
            return;
        };
        let state = match params.get("status").and_then(Value::as_str) {
            Some("starting") => Seen::Starting,
            Some("ready") => Seen::Ended(Ok(())),
            Some(status @ ("failed" | "cancelled")) => Seen::Ended(Err(params
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or(status)
                .chars()
                .filter(|character| !character.is_control())
                .take(ERROR_LIMIT)
                .collect())),
            _ => return,
        };
        let Ok(mut seen) = self.seen.lock() else {
            return;
        };
        let now = Instant::now();
        seen.retain(|_, (at, _)| now.duration_since(*at) < KEEP);
        if seen.len() >= LIMIT
            && !seen.contains_key(thread)
            && let Some(oldest) = seen
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(thread, _)| thread.clone())
        {
            seen.remove(&oldest);
        }
        seen.insert(thread.to_owned(), (now, state));
        drop(seen);
        self.ended.send_modify(|_| ());
    }

    /// Wakes every load still waiting: the session ended, so no state will come.
    pub(super) fn end(&self) {
        self.ended.send_replace(true);
    }

    /// Forgets what was kept of `thread`, before it is loaded again, so an earlier load's
    /// state is not read as this one's.
    pub(super) fn forget(&self, thread: &str) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.remove(thread);
        }
    }

    /// What this session reports of ReviewQ's tools in the conversation `thread`: an end
    /// reported by `by`, or a start reported by `quiet_by` and its end by `by`. A start with
    /// no end by then counts as failed; nothing at all by `quiet_by`, or a session that ended
    /// first, as unreported.
    pub(super) async fn connected(&self, thread: &str, quiet_by: Instant, by: Instant) -> Tools {
        let mut changed = self.ended.subscribe();
        let mut starting = false;
        loop {
            // Marked seen before the look, so a state kept after it wakes the wait below.
            let ended = *changed.borrow_and_update();
            match self.look(thread) {
                Ok(Some(Seen::Ended(Ok(())))) => return Tools::Ready,
                Ok(Some(Seen::Ended(Err(reason)))) => return Tools::Failed(reason),
                Ok(Some(Seen::Starting)) => starting = true,
                Ok(None) => {}
                Err(()) => return Tools::Unreported("its record could not be read"),
            }
            if ended {
                return Tools::Unreported("the connection to Codex closed first");
            }
            let until = if starting { by } else { quiet_by.min(by) };
            if !matches!(timeout_at(until, changed.changed()).await, Ok(Ok(()))) {
                if starting {
                    self.forget(thread);
                    return Tools::Failed("Codex reported it starting and no end in time".into());
                }
                return Tools::Unreported("Codex reported nothing in time");
            }
        }
    }

    /// The state kept of `thread`, taken out of the record when it is an end.
    fn look(&self, thread: &str) -> Result<Option<Seen>, ()> {
        let mut seen = self.seen.lock().map_err(|_| ())?;
        let state = seen.get(thread).map(|(_, state)| state.clone());
        if matches!(state, Some(Seen::Ended(_))) {
            seen.remove(thread);
        }
        Ok(state)
    }
}

/// The last state Codex reported of ReviewQ's server in one conversation.
#[derive(Clone)]
enum Seen {
    Starting,
    /// `Ok` when the server is ready, or why it is not.
    Ended(Result<(), String>),
}

/// What a load learned of ReviewQ's tools in the conversation it loaded.
pub(in crate::providers::codex) enum Tools {
    Ready,
    /// Codex reported the start failed or cancelled, or reported it starting and no end of it
    /// in time: the conversation keeps no ReviewQ tools.
    Failed(String),
    /// Codex reported nothing in time, or the session ended first. Nothing says the tools
    /// failed, so the conversation is used as it is.
    Unreported(&'static str),
}
