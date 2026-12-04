//! Claude Code's stop of a turn. A plugin with the stop call holds a request open for its
//! running turn, and a press on a session whose process ReviewQ can vouch for answers that
//! request, so the plugin stops just that turn; any other press runs the whole session's stop
//! at once. While the stop stays open, ReviewQ sends the whole session's stop again, one send
//! at a time per stop, at the heartbeat's pace, for a plugin whose call was refused and for one
//! that cannot report on a stop: once a reply named the stop, a plugin with the call carries
//! its report, or that it has none yet, in every heartbeat until a reply names it no more.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{AgentInterrupts, HostExpiry, HostProof};
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::ids::{SessionKey, TurnId};

use super::Claude;
use super::plugin_sessions::ClaudeExpiry;

#[cfg(test)]
mod tests;

/// The heartbeats that follow the one whose reply first named a stop before one with no report
/// can show a plugin that cannot report.
const REPORT_WITHIN: u64 = 2;
/// The time that passes after a reply first named a stop before a heartbeat with no report can
/// show a plugin that cannot report: the plugin's heartbeat interval. Heartbeats sent before the
/// reply was read, from the timer, a permission check or an action call, carry none.
const REPORT_TIME: Duration = Duration::from_secs(5);
/// How long the stop a session's heartbeats were named is kept with no heartbeat: a session
/// silent for 30 to 40 s has ended.
const NAMED_KEPT: Duration = Duration::from_secs(60);

/// A held request's place: the session, its turn and the presence generation that holds it.
type HeldStop = (SessionKey, TurnId, String);

/// The requests the plugin holds open for a stop, the stop each session's heartbeats are
/// named, and the stops whose whole-session stop is being sent again.
#[derive(Default)]
pub(crate) struct HeldStops {
    held: Mutex<HashMap<HeldStop, usize>>,
    named: Mutex<HashMap<SessionKey, Named>>,
    resending: Mutex<HashSet<(SessionKey, TurnId)>>,
}

/// The stop a session's heartbeats are named: the presence generation and turn, the sequence of
/// the heartbeat whose reply named it first and when, whether any heartbeat since carried a
/// report, and when the last heartbeat came.
struct Named {
    generation: String,
    turn: TurnId,
    first: u64,
    named_at: Instant,
    reports: bool,
    seen_at: Instant,
}

/// One held request, counted while it is open.
pub(crate) struct Holding<'a> {
    stops: &'a HeldStops,
    place: HeldStop,
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        if let Ok(mut held) = self.stops.held.lock()
            && let Some(count) = held.get_mut(&self.place)
        {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.place);
            }
        }
    }
}

impl HeldStops {
    /// Counts a request held for `turn` of `session` by the presence `generation` until the
    /// answer drops.
    pub(crate) fn hold(
        &self,
        session: SessionKey,
        turn: TurnId,
        generation: String,
    ) -> Holding<'_> {
        let place = (session, turn, generation);
        if let Ok(mut held) = self.held.lock() {
            *held.entry(place.clone()).or_default() += 1;
        }
        Holding { stops: self, place }
    }

    /// Notes the heartbeat `sequence` of the presence `generation` of `session`, which carried a
    /// report on a stop when `reported`, and whose reply names the stop of `turn`. Answers whether
    /// its plugin cannot report on a stop: no heartbeat since the reply first named it carried a
    /// report, this one comes `REPORT_WITHIN` after that heartbeat, and `REPORT_TIME` passed
    /// since by `now`.
    pub(crate) fn named(
        &self,
        session: &SessionKey,
        generation: &str,
        turn: &TurnId,
        sequence: u64,
        reported: bool,
        now: Instant,
    ) -> bool {
        let Ok(mut named) = self.named.lock() else {
            return false;
        };
        named.retain(|_, entry| now.duration_since(entry.seen_at) < NAMED_KEPT);
        let fresh = || Named {
            generation: generation.to_owned(),
            turn: turn.clone(),
            first: sequence,
            named_at: now,
            reports: false,
            seen_at: now,
        };
        let entry = named.entry(session.clone()).or_insert_with(fresh);
        if entry.generation != generation || entry.turn != *turn {
            *entry = fresh();
        }
        entry.reports |= reported;
        entry.seen_at = now;
        !entry.reports
            && sequence >= entry.first.saturating_add(REPORT_WITHIN)
            && now.duration_since(entry.named_at) >= REPORT_TIME
    }

    /// Forgets the stop `session`'s heartbeats were named, once a reply names none, and every
    /// one kept for a session that has stopped sending heartbeats.
    pub(crate) fn unnamed(&self, session: &SessionKey) {
        if let Ok(mut named) = self.named.lock() {
            let now = Instant::now();
            named.retain(|key, entry| {
                key != session && now.duration_since(entry.seen_at) < NAMED_KEPT
            });
        }
    }

    fn holds(&self, session: &SessionKey, turn: &TurnId, generation: &str) -> bool {
        self.held.lock().is_ok_and(|held| {
            held.keys().any(|(key, held_turn, held_generation)| {
                key == session && held_turn == turn && held_generation == generation
            })
        })
    }
}

impl Claude {
    /// Sends the whole session's stop of `guard`'s open stop again, unless a send for it still
    /// runs, or ReviewQ's records show its turn no longer running: ended, another turn running,
    /// or the session's presence gone. Its answer decides nothing: the plugin's report or
    /// ReviewQ's own records end the stop.
    pub(crate) async fn send_stop_again(&self, guard: InterruptGuard) {
        let Some(cli) = self.cli.as_ref() else {
            return;
        };
        if guard.check().await.is_err() {
            return;
        }
        let place = (
            guard.claim().target.session_key().clone(),
            guard.claim().turn.clone(),
        );
        let fresh = self
            .stops
            .resending
            .lock()
            .is_ok_and(|mut resending| resending.insert(place.clone()));
        if !fresh {
            return;
        }
        cli.stop_session(&guard).await;
        if let Ok(mut resending) = self.stops.resending.lock() {
            resending.remove(&place);
        }
    }

    /// Whether ReviewQ can vouch for the process that hosts `lead`'s session: its host is
    /// trusted and not proved gone.
    pub(crate) async fn host_trusted(&self, lead: &LeadTarget) -> bool {
        matches!(
            ClaudeExpiry
                .hosts(vec![lead.session_key().clone()], &self.store)
                .await
                .as_deref(),
            Ok([HostProof::Running])
        )
    }
}

impl AgentInterrupts for Claude {
    /// The plugin reports the running turn, so it is the one the session's presence shows.
    fn interruptible_turn(
        &self,
        _: LeadTarget,
        running: Option<TurnId>,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>> {
        Box::pin(async { Ok(running) })
    }

    /// Leaves the stop to the plugin's held request when one is open for the turn and its
    /// process is vouched for; otherwise runs the whole session's stop now.
    fn interrupt(
        &self,
        guard: InterruptGuard,
    ) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        Box::pin(async move {
            let cli = self.cli.as_ref().ok_or(Error::Unavailable)?;
            let claim = guard.claim();
            if let Some(generation) = &claim.generation
                && self
                    .stops
                    .holds(claim.target.session_key(), &claim.turn, generation)
                && self.host_trusted(&claim.target).await
            {
                return Ok(None);
            }
            Ok(cli.stop_session(&guard).await)
        })
    }

    /// One read of the job list for a stop ReviewQ's own record marked over: `interrupted` when
    /// it shows the session stopped, otherwise `rejected`.
    fn settle_interrupt(
        &self,
        claim: InterruptClaim,
        _: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        Box::pin(async move {
            let cli = self.cli.as_ref().ok_or(Error::Unavailable)?;
            Ok(Some(if cli.job_stopped(&claim).await.unwrap_or(false) {
                InterruptState::Interrupted
            } else {
                InterruptState::Rejected
            }))
        })
    }
}
