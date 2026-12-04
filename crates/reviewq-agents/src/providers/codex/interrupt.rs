//! Codex's stop of a turn. The press sends `turn/interrupt` while the named turn is the thread's
//! active one and reads the named turn's own end; nothing is decided from the reply to the send.
//! A stop left open is checked by the settling task: the named turn's end, a newer turn, Codex
//! no longer holding the named turn, the daemon that took the stop proved gone with no process
//! holding the thread, or the session read idle end it, and a turn still active is sent its stop
//! again.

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
/// How many daemons that took a stop are kept at most; a new one replaces the one kept first.
/// Each is dropped when its stop ends through this agent, so only a stop ended elsewhere, as
/// when its session no longer leads its run, leaves one to be replaced.
const MAX_STOP_SERVERS: usize = 64;

/// The daemon process that took each open stop's last `turn/interrupt`, by thread and turn,
/// while it is visible from here, with the order it was first kept in.
#[derive(Default)]
pub(super) struct StopServers(Mutex<HashMap<(String, TurnId), (u64, ProcessIdentity)>>);

impl StopServers {
    fn keep(&self, thread: &str, turn: &TurnId, process: Option<ProcessIdentity>) {
        let Ok(mut servers) = self.0.lock() else {
            return;
        };
        let key = (thread.to_owned(), turn.clone());
        let Some(process) = process else {
            servers.remove(&key);
            return;
        };
        let order = servers
            .values()
            .map(|(order, _)| *order + 1)
            .max()
            .unwrap_or(0);
        let order = servers.get(&key).map_or(order, |(kept, _)| *kept);
        if servers.len() >= MAX_STOP_SERVERS
            && !servers.contains_key(&key)
            && let Some(first) = servers
                .iter()
                .min_by_key(|(_, (order, _))| *order)
                .map(|(key, _)| key.clone())
        {
            servers.remove(&first);
        }
        servers.insert(key, (order, process));
    }

    /// Whether the daemon that took the stop is proved gone.
    fn gone(&self, thread: &str, turn: &TurnId) -> bool {
        self.0.lock().is_ok_and(|servers| {
            servers
                .get(&(thread.to_owned(), turn.clone()))
                .is_some_and(|(_, process)| process.gone())
        })
    }

    fn forget(&self, thread: &str, turn: &TurnId) {
        if let Ok(mut servers) = self.0.lock() {
            servers.remove(&(thread.to_owned(), turn.clone()));
        }
    }
}

/// The named turn as one check read it.
enum NamedTurn {
    /// The thread holds no turn.
    Empty,
    /// The latest turn is the named one.
    Latest(Turn),
    /// A newer turn was read; the named turn, when the page of turns read found it.
    Older(Option<Turn>),
    /// A newer turn was read, and Codex refuses the named turn: it does not hold it, as after
    /// an earlier prompt was edited.
    Gone,
}

impl NamedTurn {
    /// The stop's end from the named turn's own record: interrupted with an end time, or
    /// completed or failed; or, once a newer turn was read, the named turn's status, and
    /// `rejected` when Codex does not hold it.
    fn end(&self) -> Option<InterruptState> {
        match self {
            Self::Latest(turn) => match (&turn.status, turn.completed_at) {
                (TurnState::Interrupted, Some(_)) => Some(InterruptState::Interrupted),
                (TurnState::Completed | TurnState::Failed, _) => Some(InterruptState::Rejected),
                _ => None,
            },
            Self::Older(Some(turn)) if turn.status == TurnState::Interrupted => {
                Some(InterruptState::Interrupted)
            }
            Self::Older(Some(_)) | Self::Gone => Some(InterruptState::Rejected),
            Self::Empty | Self::Older(None) => None,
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

    /// One check of an open stop for the settling task: its end, or `None` to check again. An
    /// end forgets the daemon that took the stop.
    pub(super) async fn settle_stop(
        &self,
        lead: LeadTarget,
        id: TurnId,
        session: TranscriptSession,
    ) -> Result<Option<InterruptState>, Error> {
        let ended = self.check_stop(&lead, &id, session).await;
        if ended.is_some() {
            let thread = lead.binding().identity().agent_session_id().as_str();
            self.stops.forget(thread, &id);
        }
        Ok(ended)
    }

    /// The check of `settle_stop`. A named turn that is missing, or that cannot be read, ends at
    /// ReviewQ's own record of the session's activity.
    async fn check_stop(
        &self,
        lead: &LeadTarget,
        id: &TurnId,
        session: TranscriptSession,
    ) -> Option<InterruptState> {
        let thread = match self.retained_thread(lead).await {
            Ok(thread) => thread,
            Err(Error::Conflict | Error::Forbidden | Error::NotFound) => {
                return Some(InterruptState::Rejected);
            }
            Err(_) => return self.idle_end(session, None).await,
        };
        let named = match self.named_turn(&thread, id).await {
            Ok(named) => named,
            Err(_) => return self.idle_end(session, None).await,
        };
        if let Some(ended) = named.end() {
            return Some(ended);
        }
        let NamedTurn::Latest(turn) = named else {
            return self.idle_end(session, None).await;
        };
        match turn.status {
            TurnState::InProgress => {
                if self.active_managed_turn(lead).await.ok().flatten().as_ref() == Some(id) {
                    self.send_stop(lead, id).await;
                }
                None
            }
            TurnState::Interrupted
                if self.stops.gone(&thread.id, id) && self.thread_free(&thread.id).await =>
            {
                Some(InterruptState::Interrupted)
            }
            _ => self.idle_end(session, Some(&turn)).await,
        }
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

    /// The named turn's own record: the latest turn when it is the named one; otherwise the
    /// named turn read newest first, a page at each check, and when that page does not hold
    /// it, whether Codex holds it, asked by its ID. So a check takes at most four reads: the
    /// latest turn, one page of turns, and the turn's first item, asked once more with the
    /// output of tool calls when Codex refuses to leave it out.
    async fn named_turn(&self, thread: &Thread, id: &TurnId) -> Result<NamedTurn, Error> {
        let latest = self.turns(&thread.id, None, false, 1, false).await?;
        match latest.data.into_iter().next() {
            None => Ok(NamedTurn::Empty),
            Some(turn) if turn.id == id.as_str() => Ok(NamedTurn::Latest(turn)),
            Some(_) => match self.original_turn(thread, id).await? {
                Some(turn) => Ok(NamedTurn::Older(Some(turn))),
                None => match self.turn_page(&thread.id, id, true, None, 1).await {
                    Ok(_) => Ok(NamedTurn::Older(None)),
                    Err(Error::NotFound) => Ok(NamedTurn::Gone),
                    Err(error) => Err(error),
                },
            },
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
