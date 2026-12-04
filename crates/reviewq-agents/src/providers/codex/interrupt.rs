//! Codex's stop of a turn. The press sends `turn/interrupt` while the named turn is the thread's
//! active one and reads the named turn's own end; nothing is decided from the reply to the send.
//! A stop left open is checked by the settling task: the named turn's end, a newer turn, the
//! daemon that took the stop proved gone with no process holding the thread, or the session read
//! idle end it, and a turn still active is sent its stop again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::TrackedSession;
use reviewq_core::sessions::SessionState;
use reviewq_core::sessions::interrupt::InterruptState;
use reviewq_core::transcripts::TranscriptSession;
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::ids::TurnId;
use serde_json::json;

use super::Codex;
use super::session::{Thread, ThreadState, Turn, TurnState};

/// When the press reads the named turn after its send, in milliseconds.
const READS_AFTER_SEND: [u64; 3] = [0, 100, 250];

/// The daemon process that took each open stop's last `turn/interrupt`, by thread and turn,
/// while it is visible from here.
#[derive(Default)]
pub(super) struct StopServers(Mutex<HashMap<(String, TurnId), ProcessIdentity>>);

impl StopServers {
    fn keep(&self, thread: &str, turn: &TurnId, process: Option<ProcessIdentity>) {
        if let Ok(mut servers) = self.0.lock() {
            match process {
                Some(process) => servers.insert((thread.to_owned(), turn.clone()), process),
                None => servers.remove(&(thread.to_owned(), turn.clone())),
            };
        }
    }

    /// Whether the daemon that took the stop is proved gone.
    fn gone(&self, thread: &str, turn: &TurnId) -> bool {
        self.0.lock().is_ok_and(|servers| {
            servers
                .get(&(thread.to_owned(), turn.clone()))
                .is_some_and(ProcessIdentity::gone)
        })
    }

    fn forget(&self, thread: &str, turn: &TurnId) {
        if let Ok(mut servers) = self.0.lock() {
            servers.remove(&(thread.to_owned(), turn.clone()));
        }
    }
}

/// The named turn as one check read it, and whether a newer turn was read.
struct NamedTurn {
    turn: Option<Turn>,
    newer: bool,
}

impl NamedTurn {
    /// The stop's end from the named turn's own record: interrupted with an end time, or
    /// completed or failed; or, once a newer turn was read, the named turn's status.
    fn end(&self) -> Option<InterruptState> {
        let turn = self.turn.as_ref()?;
        match (&turn.status, turn.completed_at) {
            (TurnState::Interrupted, Some(_)) => Some(InterruptState::Interrupted),
            (TurnState::Completed | TurnState::Failed, _) => Some(InterruptState::Rejected),
            (TurnState::Interrupted, None) if self.newer => Some(InterruptState::Interrupted),
            _ if self.newer => Some(InterruptState::Rejected),
            _ => None,
        }
    }
}

impl Codex {
    /// The thread's active turn, when the lead's thread is active and its latest turn runs.
    pub(super) async fn active_managed_turn(
        &self,
        lead: &LeadTarget,
    ) -> Result<Option<TurnId>, Error> {
        let thread = self.verified_thread(lead).await?;
        match thread.status {
            ThreadState::Active { .. } => {}
            ThreadState::Idle => return Ok(None),
            _ => return Err(Error::Unavailable),
        }
        let latest = self.turns(&thread.id, None, false, 1, false).await?;
        latest
            .data
            .first()
            .filter(|turn| turn.status == TurnState::InProgress)
            .map(|turn| turn.id.parse().map_err(|_| Error::Unavailable))
            .transpose()
    }

    /// The press: sends the stop while `id` is the thread's active turn, then reads the named
    /// turn's end three times. A thread Codex refuses ends the stop `rejected`; `None` leaves it
    /// open for the settling task.
    pub(super) async fn stop_exact_turn(
        &self,
        lead: LeadTarget,
        id: TurnId,
    ) -> Result<Option<InterruptState>, Error> {
        match self.active_managed_turn(&lead).await {
            Ok(Some(current)) if current == id => self.send_stop(&lead, &id).await,
            Ok(_) => {}
            Err(Error::Conflict | Error::Forbidden | Error::NotFound) => {
                return Ok(Some(InterruptState::Rejected));
            }
            Err(_) => return Ok(None),
        }
        for delay in READS_AFTER_SEND {
            if delay != 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let Ok(thread) = self.retained_thread(&lead).await else {
                continue;
            };
            if let Ok(named) = self.named_turn(&thread, &id).await
                && let Some(state) = named.end()
            {
                self.stops.forget(&thread.id, &id);
                return Ok(Some(state));
            }
        }
        Ok(None)
    }

    /// One check of an open stop for the settling task: its end, or `None` to check again.
    pub(super) async fn settle_stop(
        &self,
        lead: LeadTarget,
        id: TurnId,
        session: TranscriptSession,
    ) -> Result<Option<InterruptState>, Error> {
        let thread = match self.retained_thread(&lead).await {
            Ok(thread) => thread,
            Err(Error::Conflict | Error::Forbidden | Error::NotFound) => {
                return Ok(Some(InterruptState::Rejected));
            }
            Err(_) => return Ok(self.idle_end(session, None).await),
        };
        let named = self.named_turn(&thread, &id).await?;
        let ended = match &named.turn {
            _ if named.end().is_some() => named.end(),
            None => None,
            Some(turn) if turn.status == TurnState::InProgress => {
                if self
                    .active_managed_turn(&lead)
                    .await
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(&id)
                {
                    self.send_stop(&lead, &id).await;
                }
                return Ok(None);
            }
            Some(turn)
                if turn.status == TurnState::Interrupted
                    && self.stops.gone(&thread.id, &id)
                    && self.thread_free(&thread.id).await =>
            {
                Some(InterruptState::Interrupted)
            }
            Some(turn) => self.idle_end(session, Some(turn)).await,
        };
        if ended.is_some() {
            self.stops.forget(&thread.id, &id);
        }
        Ok(ended)
    }

    /// Sends `turn/interrupt` for `id` and keeps the daemon that took it. Its reply decides
    /// nothing.
    async fn send_stop(&self, lead: &LeadTarget, id: &TurnId) {
        let thread = lead.binding().identity().agent_session_id().as_str();
        if let Ok(process) = self
            .connection
            .interrupt(json!({"threadId": thread, "turnId": id.as_str()}))
            .await
        {
            self.stops.keep(thread, id, process);
        }
    }

    /// The named turn's own record: the latest turn when it is the named one, otherwise the
    /// named turn read newest first, a page at each check.
    async fn named_turn(&self, thread: &Thread, id: &TurnId) -> Result<NamedTurn, Error> {
        let latest = self.turns(&thread.id, None, false, 1, false).await?;
        match latest.data.into_iter().next() {
            Some(turn) if turn.id == id.as_str() => Ok(NamedTurn {
                turn: Some(turn),
                newer: false,
            }),
            Some(_) => Ok(NamedTurn {
                turn: self.original_turn(thread, id).await?,
                newer: true,
            }),
            None => Ok(NamedTurn {
                turn: None,
                newer: false,
            }),
        }
    }

    /// The end ReviewQ's own record gives a stop whose named turn does not run: when today's
    /// read of the session's activity gives it idle or failed, `interrupted` if the named turn
    /// reads interrupted and otherwise `rejected`. `None` while the session may still run it.
    async fn idle_end(
        &self,
        session: TranscriptSession,
        turn: Option<&Turn>,
    ) -> Option<InterruptState> {
        let target = TrackedSession {
            session,
            known_failure: None,
            child_cursor: None,
            started_at_ms: 0,
            questions: Vec::new(),
            idle_decides: true,
        };
        let phase = self.attention(target).await.ok()??.activity?.phase;
        matches!(phase, SessionState::Idle | SessionState::Failed).then(|| {
            if turn.is_some_and(|turn| turn.status == TurnState::Interrupted) {
                InterruptState::Interrupted
            } else {
                InterruptState::Rejected
            }
        })
    }
}
