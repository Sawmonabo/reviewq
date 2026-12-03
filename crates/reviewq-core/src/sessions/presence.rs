//! Presence: whether a session's agent is running and reachable, from its heartbeats and
//! the events it reports, and the end of a presence that went silent or whose process died.
//!
//! A presence reports every 5 seconds and is stored with the wall-clock time of its last
//! report, or 0 once it is stored as ended.
//!
//! - Live: it reported within the last 30 seconds and not more than 5 seconds ahead of the
//!   wall clock. Live needs no watch.
//! - Gone: it is stored as ended, or ReviewQ has watched for 35 seconds without a break and
//!   it is not live.
//! - Unknown: anything else. A stopped service, a stopped or sleeping machine and a clock step
//!   all look like silence from an agent that is still running, so silence counts only once
//!   the watch has run 35 seconds unbroken, and unknown lasts at most that long.
//!
//! The watch breaks when the wall clock and elapsed time move apart, as across a suspend,
//! which `Instant` (`CLOCK_MONOTONIC` on Linux) does not count, or a clock step; and when two
//! readings lie further apart than the tick that reads it, as across a stopped ReviewQ
//! process, which both clocks count.
//!
//! Once the watch has run that long, live and gone are exact opposites. A reader that acts
//! on presence asks `reviewq_presence_live(seen_at_ms)`, one that acts on absence asks
//! `reviewq_presence_gone(seen_at_ms)`, and a display shows the stored state while
//! `NOT reviewq_presence_gone(seen_at_ms)`. Each answers NULL for a missing report time.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, RunId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::services::Presence;
use crate::queue;
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::linking::{allow_target, ensure_lead};
use crate::sessions::session_state::{activity_columns, record_session_state};
use crate::sessions::turns::record_turn;
use crate::sessions::{
    ClaudeWorkflowContext, PresenceReply, PresenceReport, SessionState, TurnResult,
};
use crate::sqlite::hosts::claude::{host, workflow};
use crate::{Core, Error};

/// How long a presence may stay silent before it counts as gone.
pub(crate) const SILENCE: Duration = Duration::from_secs(30);
/// How long ReviewQ watches without a break before silence counts: the 30 seconds a presence
/// may stay silent, and one more of its 5-second reports.
const WATCH_BEFORE_SILENCE_COUNTS: Duration = Duration::from_secs(35);
/// How far the wall clock may move apart from elapsed time between two reads. More means the
/// machine slept or the clock was set, and stored report times say nothing yet.
const CLOCK_TOLERANCE: Duration = Duration::from_secs(5);
/// How often ReviewQ reads the watch at least, from its periodic tick. Readings further apart
/// than this and the tolerance mean ReviewQ was not running.
pub const WATCH_TICK: Duration = Duration::from_secs(10);

/// Since when ReviewQ has watched presences without a break. One per open store.
pub(crate) struct PresenceWatch(Mutex<Watch>);

impl PresenceWatch {
    /// A watch that begins now, as ReviewQ opens its store.
    pub(crate) fn start() -> Self {
        let now = Instant::now();
        Self(Mutex::new(Watch {
            since: now,
            read: (now, SystemTime::now()),
        }))
    }

    /// The wall-clock time in Unix milliseconds, and whether the watch has run long enough
    /// for silence to count. Starts the watch again when the wall clock and elapsed time moved
    /// apart since the last read, or when that read is longer ago than a tick allows.
    pub(crate) fn now(&self) -> (i64, bool) {
        let now = (Instant::now(), SystemTime::now());
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let elapsed = now.0.duration_since(watch.read.0);
        let apart = match now.1.duration_since(watch.read.1) {
            Ok(wall) => wall.abs_diff(elapsed),
            Err(backwards) => backwards.duration() + elapsed,
        };
        if apart > CLOCK_TOLERANCE || elapsed > WATCH_TICK + CLOCK_TOLERANCE {
            watch.since = now.0;
        }
        watch.read = now;
        let established = now.0.duration_since(watch.since) >= WATCH_BEFORE_SILENCE_COUNTS;
        let wall = now.1.duration_since(UNIX_EPOCH).unwrap_or_default();
        (millis(wall), established)
    }

    /// The state of a presence that last reported at `seen`, now.
    fn state(&self, seen: i64) -> PresenceState {
        let (wall, established) = self.now();
        presence_state(seen, established, wall)
    }

    /// Lets silence count from now on, as if ReviewQ had already watched long enough.
    #[cfg(test)]
    pub(crate) fn watched_long_enough(&self) {
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        watch.since = now
            .checked_sub(WATCH_BEFORE_SILENCE_COUNTS)
            .unwrap_or(watch.since);
        watch.read = (now, SystemTime::now());
    }

    /// As if ReviewQ had been stopped for `gap` since the last reading, which moves both clocks.
    #[cfg(test)]
    pub(crate) fn stopped_for(&self, gap: Duration) {
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (elapsed, wall) = watch.read;
        watch.read = (elapsed.checked_sub(gap).unwrap_or(elapsed), wall - gap);
    }
}

struct Watch {
    since: Instant,
    read: (Instant, SystemTime),
}

/// Whether a session's agent is there, as its last report and the watch tell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PresenceState {
    Live,
    Unknown,
    Gone,
}

pub enum PresenceEvent {
    PermissionPending,
    /// Claude began or finished displaying a message, which the session's history shows.
    Display,
    Disconnected {
        generation: String,
    },
}

impl Core {
    /// Stores each presence that counts as gone by silence, or whose trusted host process is
    /// proven dead, as ended, as an agent that reports disconnecting is, and announces each
    /// change. Reads first, and opens a write only when one is to end. The runtime calls it
    /// at startup and every `WATCH_TICK`, and it reads the watch each time even with no
    /// presence stored, so a longer gap between readings means ReviewQ was not running.
    pub async fn end_companions(&self) -> Result<(), Error> {
        self.0.sessions.presence.now();
        let ending = self
            .store()
            .read(|db| {
                let mut statement = db.prepare_cached(&format!(
                    "SELECT s.run_id, p.session_key, p.generation,
                       reviewq_presence_gone(p.seen_at_ms), {}
                     FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
                     JOIN sessions s USING(session_key)
                     WHERE p.seen_at_ms<>0
                       AND (c.trust_state='trusted' OR reviewq_presence_gone(p.seen_at_ms))",
                    host::COLUMNS
                ))?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, bool>(3)?,
                        host::trusted(row, 4)?,
                    ))
                })?;
                let mut ending = Vec::new();
                for row in rows {
                    let (run, session, generation, silent, host) = row?;
                    if silent || host.is_some_and(|host| host.is_dead()) {
                        ending.push((parse(&run)?, parse(&session)?, generation, silent));
                    }
                }
                Ok::<_, Error>(ending)
            })
            .await?;
        if ending.is_empty() {
            return Ok(());
        }
        self.store()
            .write(move |tx| {
                for (run, session, generation, silent) in &ending {
                    store_ended(tx, run, session, generation, *silent)?;
                }
                Ok(())
            })
            .await
    }
}

impl Presence for Core {
    fn claude_workflow_context(
        &self,
        lead: LeadTarget,
        turn: Option<TurnId>,
    ) -> BoxFuture<'_, Result<ClaudeWorkflowContext, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| workflow::context(db, lead, turn))
                .await
        })
    }

    fn record_turn(
        &self,
        lead: LeadTarget,
        result: TurnResult,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_turn(tx, &lead, result))
                .await
        })
    }

    fn claude_companion_available(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    let lead = crate::sessions::lead_for_run(db, target.run_id())?
                        .ok_or(Error::NotFound)?;
                    if lead.target() != &target {
                        return Err(Error::NotFound);
                    }
                    allow_target(db, &actor, &lead)?;
                    if lead.binding().identity().provider() != HostProvider::Claude {
                        return Ok(None);
                    }
                    // It tells the model the session is there, so it needs a live presence.
                    let fresh = db
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM session_presence WHERE session_key=?1
                       AND reviewq_presence_live(seen_at_ms))",
                        )?
                        .query_row([target.session_key().as_str()], |row| row.get(0))?;
                    Ok(Some(fresh))
                })
                .await
        })
    }

    fn event(
        &self,
        lead: LeadTarget,
        event: crate::sessions::PresenceEvent,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_classic(tx, lead, event))
                .await
        })
    }

    fn prove_claude_companion(
        &self,
        session: SessionKey,
        proof: Option<[u8; 32]>,
        admit_gone: bool,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store().read(move |db| {
                let (stored, gone, known): (Option<Vec<u8>>, Option<bool>, bool) = db
                    .prepare_cached(
                        "SELECT (SELECT proof_sha256 FROM claude_plugin_sessions WHERE session_key=?1),
                           (SELECT reviewq_presence_gone(seen_at_ms) FROM session_presence WHERE session_key=?1),
                           EXISTS(SELECT 1 FROM sessions WHERE session_key=?1)",
                    )?
                    .query_row([session.as_str()], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?;
                match stored {
                    Some(stored) if proof.is_some_and(|proof| stored == proof) => Ok(()),
                    Some(_) if admit_gone && gone == Some(true) => Ok(()),
                    None if admit_gone || !known => Ok(()),
                    _ => Err(Error::Unauthorized),
                }
            })
            .await
        })
    }

    fn report(
        &self,
        lead: LeadTarget,
        observation: PresenceReport,
    ) -> BoxFuture<'_, Result<Snapshot<PresenceReply>, Error>> {
        Box::pin(async move {
            observation.validate()?;
            self.store()
                .write(move |tx| heartbeat(tx, lead, observation))
                .await?
        })
    }
}

/// Whether `lead`'s presence is neither live nor gone.
pub(crate) fn presence_unknown(db: &Connection, lead: &LeadTarget) -> Result<bool, Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM session_presence WHERE session_key=?1 AND {})",
        unknown("seen_at_ms")
    );
    Ok(db
        .prepare_cached(&sql)?
        .query_row([lead.session_key().as_str()], |row| row.get(0))?)
}

/// An SQL condition: the presence whose report time is the expression `seen` is unknown.
/// A reader that would act on absence waits while it holds.
pub(crate) fn unknown(seen: &str) -> String {
    format!("(NOT reviewq_presence_live({seen}) AND NOT reviewq_presence_gone({seen}))")
}

/// The one rule of presence: a report at `seen_at_ms` (0 once ended) at wall-clock time
/// `now_ms`, with the watch `established` or not.
pub(crate) fn presence_state(seen_at_ms: i64, established: bool, now_ms: i64) -> PresenceState {
    if seen_at_ms == 0 {
        PresenceState::Gone
    } else if live(seen_at_ms, now_ms) {
        PresenceState::Live
    } else if established {
        PresenceState::Gone
    } else {
        PresenceState::Unknown
    }
}

/// Registers `reviewq_presence_live(seen_at_ms)` and `reviewq_presence_gone(seen_at_ms)` on
/// a connection of the store that owns `watch`.
pub(crate) fn register(db: &Connection, watch: &Arc<PresenceWatch>) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS;
    let live = Arc::clone(watch);
    db.create_scalar_function("reviewq_presence_live", 1, flags, move |context| {
        Ok(context
            .get::<Option<i64>>(0)?
            .map(|seen| live.state(seen) == PresenceState::Live))
    })?;
    let gone = Arc::clone(watch);
    db.create_scalar_function("reviewq_presence_gone", 1, flags, move |context| {
        Ok(context
            .get::<Option<i64>>(0)?
            .map(|seen| gone.state(seen) == PresenceState::Gone))
    })
}

/// Stores whether a permission prompt waits in `session`, the neutral copy of the agent's
/// own permission columns, which every permission move sets in its own transaction. Writes
/// only a change.
pub(crate) fn set_permission_pending(
    db: &Connection,
    session: &str,
    pending: bool,
) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE sessions SET permission_pending=?2 WHERE session_key=?1 AND permission_pending<>?2",
    )?
    .execute(params![session, pending])?;
    Ok(())
}

fn heartbeat(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    observation: PresenceReport,
) -> Result<Result<Snapshot<PresenceReply>, Error>, Error> {
    let db = &**tx;
    let native = lead.binding().identity();
    if native.provider() != HostProvider::Claude
        || crate::sessions::lead_for_run(db, lead.run_id())?.as_ref() != Some(&lead)
    {
        return Err(Error::NotFound);
    }
    allow_target(db, &Actor::agent_session(native.clone()), &lead)?;
    let key = lead.session_key().as_str();
    let now = unix_millis().ok_or(Error::Internal)?;
    // A stored presence whose trusted host is proven dead ends now. A report of its own
    // generation, as from a helper that outlived the process, is refused; another generation
    // takes the session over at once.
    if let Some(generation) = host::dead_generation(db, key)? {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        if generation == observation.generation {
            return Ok(Err(Error::StaleRevision));
        }
    }
    let db = &**tx;
    // Whether the queue showed the presence, and whether this report binds a permission
    // prompt that arrived while the presence was unknown: to the turn it names when that turn
    // is still running, whatever its generation, since a newer generation that takes over
    // mid-turn was refused while the stored one was unknown and its prompt landed there. A
    // report with no turn or an ended one drops the prompt: a newer generation's first report
    // names none, so a prompt of the process it replaced is dropped. The stored generation,
    // turn and proof are read here, before the presence is written, because the plugin's own
    // columns below are kept or reset by comparing the report with them.
    let turn = observation.turn.as_ref().map(|value| value.as_str());
    let stored = db
        .prepare_cached(
            "SELECT NOT reviewq_presence_gone(p.seen_at_ms), c.permission_unbound=1 AND ?2 IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2),
               p.generation, p.turn_id, c.proof_sha256=?3
             FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
             WHERE p.session_key=?1",
        )?
        .query_row(params![key, turn, observation.proof.as_slice()], |row| {
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .optional()?;
    let (was_connected, binds, generation, stored_turn, proven) = stored
        .map_or((false, false, None, None, false), |stored| {
            (stored.0, stored.1, Some(stored.2), stored.3, stored.4)
        });
    let step = observation.step.map(|value| value as i64);
    let recorded = db.prepare_cached(
        "INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,turn_id,turn_step,
           model,effort,latest_user_item_id,latest_user_turn_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(session_key) DO UPDATE SET
            generation=excluded.generation, sequence=excluded.sequence, seen_at_ms=excluded.seen_at_ms,
            turn_id=excluded.turn_id, turn_step=excluded.turn_step,
            model=excluded.model, effort=excluded.effort,
            latest_user_item_id=excluded.latest_user_item_id,
            latest_user_turn_id=excluded.latest_user_turn_id
         WHERE (generation=excluded.generation AND ?11 AND sequence<excluded.sequence) OR
               (generation<>excluded.generation AND reviewq_presence_gone(seen_at_ms))",
    )?.execute(params![key, observation.generation, observation.sequence as i64, now, turn, step,
        observation.model, observation.effort,
        observation.latest_prompt.as_ref().map(|value| value.as_str()),
        observation.latest_prompt_turn.as_ref().map(|value| value.as_str()), proven])?;
    if recorded == 0 {
        return Err(Error::StaleRevision);
    }
    let (host_pid, host_start, host_boot, host_namespace) = host::params(observation.host.as_ref());
    // The plugin's own columns. The permission prompt stays bound only to the same generation
    // and turn at a step not past it, unless this report binds the one stored unbound.
    let (pending, blocked): (bool, bool) = db
        .prepare_cached(&format!(
        "INSERT INTO claude_plugin_sessions(session_key,proof_sha256,host_pid,host_start,host_boot,
           host_namespace,host_since_ms,latest_prompt_manual)
         VALUES(?1,?2,?3,?4,?5,?6,CASE WHEN ?3 IS NULL THEN NULL ELSE ?7 END,?8)
         ON CONFLICT(session_key) DO UPDATE SET
            {},
            proof_sha256=excluded.proof_sha256,
            permission_turn_id=CASE
              WHEN ?9 THEN ?10
              WHEN ?12=?14 AND ?13 IS ?10 AND coalesce(?11,-1)<=coalesce(permission_step,-1)
              THEN permission_turn_id ELSE NULL END,
            permission_step=CASE WHEN ?9 THEN ?11 ELSE permission_step END,
            permission_unbound=0,
            latest_prompt_manual=excluded.latest_prompt_manual
         RETURNING permission_turn_id IS NOT NULL OR permission_unbound=1,
           coalesce(permission_turn_id=?10,0)", host::upsert()))?
        .query_row(
            params![
                key,
                observation.proof.as_slice(),
                host_pid,
                host_start,
                host_boot,
                host_namespace,
                now,
                observation.latest_prompt_manual,
                binds,
                turn,
                step,
                generation,
                stored_turn,
                observation.generation
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    set_permission_pending(db, key, pending)?;
    let mut visible = !was_connected;
    let mut attention = Vec::new();
    if binds && let Some(turn) = &observation.turn {
        attention.extend(permission_alert(db, &lead, turn.to_string())?);
    }
    if let Some(activity) = observation.activity {
        let (phase, questions) = if blocked {
            (Some("blocked"), true)
        } else {
            activity_columns(Some(activity))
        };
        let kind = if activity.has_questions && observation.turn.is_some() {
            observation
                .question_id
                .as_ref()
                .map(|question| (NotificationKind::AgentQuestion, question.to_string()))
        } else if activity.phase == SessionState::Failed {
            if let Some(turn) = &observation.turn {
                let failed: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2 AND generation=?3 AND normal=0)",
                    params![key,turn.as_str(),observation.generation], |row|row.get(0),
                )?;
                failed.then(|| (NotificationKind::AgentFailure, turn.to_string()))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((kind, native_ref)) = kind
            && let Some(id) = crate::notifications::record_agent_attention(
                db,
                HostProvider::Claude,
                lead.target(),
                crate::notifications::NativeOccurrence {
                    kind,
                    native_ref,
                    at_ms: Some(now),
                    desktop_episode: None,
                    label: None,
                },
            )?
        {
            attention.push(id);
        }
        visible |= record_session_state(db, key, phase, questions)?;
    }
    if visible {
        queue::advance(db)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Queue,
                ResourceKey::Run(Some(lead.run_id().clone())),
                ResourceKey::Review(Some(lead.review_id().clone())),
                ResourceKey::Session(Some(lead.session_key().clone())),
            ],
        )?;
    }
    crate::notifications::publish(tx, &attention)?;
    let label = tx.query_row(
        "SELECT project_path || ' · !' || iid FROM reviews WHERE review_id=?1",
        [lead.review_id().as_str()],
        |row| row.get(0),
    )?;
    Ok(Ok(snapshot(tx, PresenceReply { label })?))
}

fn record_classic(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    event: PresenceEvent,
) -> Result<(), Error> {
    let db = &**tx;
    ensure_lead(db, &lead)?;
    let key = lead.session_key().as_str();
    if let PresenceEvent::Disconnected { generation } = event {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        return Ok(());
    }
    // Claude runs this hook as a command from the running session, and a hook that fails is
    // not sent again, so the event shows the session present and is accepted until the
    // presence counts as gone. While the presence is live, its stored turn is the one
    // running; while it is unknown, that turn may be out of date.
    let presence: Option<(bool, Option<String>)> = db
        .query_row(
            "SELECT reviewq_presence_live(p.seen_at_ms),
               CASE WHEN s.state IN ('working','blocked') THEN p.turn_id END
             FROM session_presence p JOIN sessions s USING(session_key)
             WHERE p.session_key=?1 AND NOT reviewq_presence_gone(p.seen_at_ms)",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((live, active)) = presence else {
        return Err(Error::Unavailable);
    };
    if !live && matches!(event, PresenceEvent::PermissionPending) {
        // Stored unbound and shown as blocked now; the presence's next report binds it to the
        // turn and step it names and raises the alert for that turn.
        let changed = db.execute(
            "UPDATE claude_plugin_sessions SET permission_unbound=1 WHERE session_key=?1 AND permission_unbound=0",
            [key],
        )?;
        if changed != 0 {
            set_permission_pending(db, key, true)?;
            record_session_state(db, key, Some("blocked"), true)?;
            affected(tx, &lead)?;
        }
        return Ok(());
    }
    if matches!(event, PresenceEvent::Display) {
        // A message Claude began or finished displaying shows in the session's history.
        crate::events::record(
            tx,
            &[ResourceKey::History(Some(lead.session_key().clone()))],
        )?;
        return Ok(());
    }
    let Some(active) = active else {
        return Err(Error::Unavailable);
    };
    match event {
        PresenceEvent::PermissionPending => {
            let changed = db.execute(
                "UPDATE claude_plugin_sessions SET permission_turn_id=?2,
                   permission_step=(SELECT turn_step FROM session_presence WHERE session_key=?1),
                   permission_unbound=0
                 WHERE session_key=?1 AND permission_turn_id IS NOT ?2
                   AND NOT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2)",
                params![key, active],
            )?;
            if changed != 0 {
                set_permission_pending(db, key, true)?;
                record_session_state(db, key, Some("blocked"), true)?;
                if let Some(event) = permission_alert(db, &lead, active)? {
                    crate::notifications::publish(tx, &[event])?;
                }
                affected(tx, &lead)?;
            }
        }
        _ => return Err(Error::Conflict),
    }
    Ok(())
}

/// Raises the alert that `lead`'s session waits on permission in `turn`, once per turn.
fn permission_alert(
    db: &Connection,
    lead: &LeadTarget,
    turn: String,
) -> Result<Option<NotificationId>, Error> {
    let occurrence = crate::notifications::NativeOccurrence {
        kind: NotificationKind::AgentPermission,
        native_ref: turn,
        at_ms: Some(unix_millis().ok_or(Error::Internal)?),
        desktop_episode: None,
        label: None,
    };
    crate::notifications::record_agent_attention(
        db,
        crate::sessions::identity::HostProvider::Claude,
        lead.target(),
        occurrence,
    )
}

/// Stores `generation` of the presence of `session` as ended, which counts as gone at once,
/// and announces the change. A presence that said it disconnected is ended as it is; with
/// `if_silent`, as the tick ends presences that went silent, only while it still counts as
/// gone, because a report may have landed since the tick read it. The next report of the same
/// generation makes it live again, and a different generation may take it over at once.
fn store_ended(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    if_silent: bool,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE session_presence SET seen_at_ms=0 WHERE session_key=?1 AND generation=?2
           AND seen_at_ms<>0 AND (?3=0 OR reviewq_presence_gone(seen_at_ms))",
        params![session.as_str(), generation, if_silent],
    )?;
    if changed != 0 {
        announce(tx, run, session)?;
    }
    Ok(())
}

fn affected(tx: &mut WriteTransaction<'_>, lead: &LeadTarget) -> Result<(), Error> {
    announce(tx, lead.run_id(), lead.session_key())
}

fn announce(tx: &mut WriteTransaction<'_>, run: &RunId, session: &SessionKey) -> Result<(), Error> {
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Run(Some(run.clone())),
            ResourceKey::Session(Some(session.clone())),
        ],
    )?;
    Ok(())
}

/// Whether a report at `seen` is live at wall-clock time `wall`.
fn live(seen: i64, wall: i64) -> bool {
    seen > wall.saturating_sub(millis(SILENCE))
        && seen <= wall.saturating_add(millis(CLOCK_TOLERANCE))
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
