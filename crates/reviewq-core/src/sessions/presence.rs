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
use reviewq_protocol::ids::{InputId, NotificationId, RunId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, params};

pub use facts::{PresenceGeneration, ProofFacts, StoredPresence, proof_facts, stored_presence};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::AgentProvider;
use crate::providers::agents::services::{AgentStore, Presence};
use crate::queue;
use crate::sessions::linking::{allow_target, ensure_lead};
use crate::sessions::session_state::{activity_columns, record_session_state};
use crate::sessions::turns::record_turn;
use crate::sessions::{SessionActivity, SessionState, Sessions, TurnResult};
use crate::{Core, Error};
use facts::{OpenPresences, open_presences};

mod facts;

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

    /// As if ReviewQ had watched without a break for as long as silence needs to count.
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

    /// The state of a presence that last reported at `seen`, now.
    fn state(&self, seen: i64) -> PresenceState {
        let (wall, established) = self.now();
        presence_state(seen, established, wall)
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

/// The agent's half of a write: core runs it inside its own write, after its own reads, so
/// both commit or neither does, and an error from it fails the whole write. `I` is what core
/// hands it from that write.
pub type AgentWrite<T, I = ()> =
    Box<dyn FnOnce(&mut WriteTransaction<'_>, I) -> Result<T, Error> + Send>;

pub enum PresenceEvent {
    /// The agent began or finished displaying a message, which the session's history shows.
    Display,
    Disconnected {
        generation: String,
    },
}

/// One report of a session's presence: what core stores of it. The agent checks the report
/// before it hands it over.
pub struct PresenceReport {
    pub generation: String,
    pub sequence: u64,
    pub activity: Option<SessionActivity>,
    pub turn: Option<TurnId>,
    pub step: Option<u64>,
    pub question_id: Option<InputId>,
    pub latest_prompt: Option<InputId>,
    pub latest_prompt_turn: Option<TurnId>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub struct PresenceReply {
    pub label: String,
}

/// The agent's own steps of a presence report, which core runs inside the report's write in
/// this order: `check` over the stored presence core read by the session's key, before a dead
/// presence is ended, and `write` after the report is stored.
pub struct PresenceSteps {
    pub check: AgentWrite<PresenceCheck, Option<StoredPresence>>,
    pub write: AgentWrite<AgentPresence, StoredReport>,
}

/// What the agent's own row says of a report, beside the stored presence. All false and no
/// row before the session's first report.
pub struct PresenceCheck {
    /// The stored presence's process is proven dead, so it ends before the report is stored.
    pub dead: bool,
    /// The stored presence is not gone, so the queue shows it.
    pub connected: bool,
    /// The report carries the proof the stored generation registered.
    pub proof_matches: bool,
    /// The report binds a permission prompt that arrived while the presence was unknown.
    pub binds_permission: bool,
    pub stored: Option<PresenceRow>,
}

/// The stored presence of a session as the agent's check read it, before the report.
pub struct PresenceRow {
    pub generation: String,
    pub turn_id: Option<String>,
}

/// What core hands the agent's write: its check and the time core stored the report at.
pub struct StoredReport {
    pub check: PresenceCheck,
    pub seen_at_ms: i64,
}

/// What the agent's own row says once the report is written.
pub struct AgentPresence {
    /// A permission prompt waits in the session.
    pub permission_pending: bool,
    /// The prompt waits in the turn the report names, so the session is blocked.
    pub blocked: bool,
}

/// A session's presence as core read it for a permission prompt the agent reports.
pub struct PermissionPresence {
    pub live: bool,
    /// The turn the session is running, while it is working or blocked.
    pub running_turn: Option<String>,
    /// The step of the turn the presence last reported.
    pub turn_step: Option<i64>,
    /// The running turn already ended.
    pub running_turn_ended: bool,
}

/// What the agent's permission write changed: only the mark of a prompt that arrived while
/// the presence was unknown, the prompt bound to the running turn, or nothing.
pub enum PermissionChange {
    None,
    Unbound,
    Bound,
}

impl Sessions<'_> {
    /// Stores each presence that counts as gone by silence as ended, as an agent that reports
    /// disconnecting is, and announces each change; then each agent that reports presence
    /// ends those of the rest whose process it proves dead. Reads first, and opens a write
    /// only when one is to end. The runtime calls it at startup and every `WATCH_TICK`, and it
    /// reads the watch each time even with no presence stored, so a longer gap between
    /// readings means ReviewQ was not running.
    pub async fn end_presences(&self) -> Result<(), Error> {
        let core = self.core;
        core.0.sessions.presence.now();
        let agents: Vec<Arc<dyn AgentProvider>> = core
            .providers()?
            .agents()
            .iter()
            .filter(|agent| agent.provider.sessions().host_expiry().is_some())
            .map(|agent| Arc::clone(&agent.provider))
            .collect();
        let OpenPresences { silent, not_gone } = core.store().read(|db| open_presences(db)).await?;
        if !silent.is_empty() {
            core.store()
                .write(move |tx| {
                    for presence in &silent {
                        store_ended(
                            tx,
                            &presence.run,
                            &presence.session,
                            &presence.generation,
                            true,
                        )?;
                    }
                    Ok::<_, Error>(())
                })
                .await?;
        }
        if not_gone.is_empty() {
            return Ok(());
        }
        let store = AgentStore::new(core);
        for agent in &agents {
            if let Some(expiry) = agent.sessions().host_expiry() {
                expiry
                    .end_dead_hosts(not_gone.clone(), &store, core)
                    .await?;
            }
        }
        Ok(())
    }
}

impl Presence for Core {
    fn record_turn(
        &self,
        lead: LeadTarget,
        result: TurnResult,
        write: AgentWrite<()>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_turn(tx, &lead, result, write))
                .await
        })
    }

    fn presence_live(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>, Error>> {
        Box::pin(async move {
            let reporting: Vec<&'static str> = self
                .providers()?
                .agents()
                .with(|capabilities| capabilities.reports_presence)
                .map(|agent| agent.provider.descriptor().id)
                .collect();
            self.store()
                .read(move |db| {
                    let lead = crate::sessions::lead_for_run(db, target.run_id())?
                        .ok_or(Error::NotFound)?;
                    if lead.target() != &target {
                        return Err(Error::NotFound);
                    }
                    allow_target(db, &actor, &lead)?;
                    let provider = lead.binding().identity().provider();
                    if !reporting.contains(&provider.as_str()) {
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

    fn end(&self, presence: PresenceGeneration) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    store_ended(
                        tx,
                        &presence.run,
                        &presence.session,
                        &presence.generation,
                        false,
                    )
                })
                .await
        })
    }

    fn event(&self, lead: LeadTarget, event: PresenceEvent) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_event(tx, lead, event))
                .await
        })
    }

    fn permission(
        &self,
        lead: LeadTarget,
        write: AgentWrite<PermissionChange, PermissionPresence>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_permission(tx, lead, write))
                .await
        })
    }

    fn report(
        &self,
        lead: LeadTarget,
        report: PresenceReport,
        steps: PresenceSteps,
    ) -> BoxFuture<'_, Result<Snapshot<PresenceReply>, Error>> {
        Box::pin(async move {
            let reports_presence = self
                .providers()?
                .agents()
                .get(lead.binding().identity().provider())?
                .provider
                .descriptor()
                .capabilities
                .reports_presence;
            self.store()
                .write(move |tx| heartbeat(tx, lead, reports_presence, report, steps))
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
    reports_presence: bool,
    report: PresenceReport,
    steps: PresenceSteps,
) -> Result<Result<Snapshot<PresenceReply>, Error>, Error> {
    let db = &**tx;
    let identity = lead.binding().identity();
    if !reports_presence
        || crate::sessions::lead_for_run(db, lead.run_id())?.as_ref() != Some(&lead)
    {
        return Err(Error::NotFound);
    }
    allow_target(db, &Actor::agent_session(identity.clone()), &lead)?;
    let key = lead.session_key().as_str();
    let now = unix_millis().ok_or(Error::Internal)?;
    // Whether the stored presence's process is proven dead, whether the queue showed the
    // presence, whether the report carries the stored proof and whether it binds a permission
    // prompt, read before the presence is written, because the agent's own row is kept or
    // reset by comparing the report with the stored presence.
    let stored = stored_presence(db, lead.session_key(), report.turn.as_ref(), None)?;
    let generation = stored.as_ref().map(|stored| stored.generation.clone());
    let check = (steps.check)(tx, stored)?;
    // A stored presence whose process is proven dead ends now, and no longer shows. A report
    // of its own generation, as from a helper that outlived the process, is refused; another
    // generation takes the session over at once.
    if check.dead
        && let Some(generation) = generation
    {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        if generation == report.generation {
            return Ok(Err(Error::StaleRevision));
        }
    }
    let (was_connected, binds, proven) = (
        check.connected && !check.dead,
        check.binds_permission,
        check.proof_matches,
    );
    let db = &**tx;
    let turn = report.turn.as_ref().map(|value| value.as_str());
    let step = report.step.map(|value| value as i64);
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
    )?.execute(params![key, report.generation, report.sequence as i64, now, turn, step,
        report.model, report.effort,
        report.latest_prompt.as_ref().map(|value| value.as_str()),
        report.latest_prompt_turn.as_ref().map(|value| value.as_str()), proven])?;
    if recorded == 0 {
        return Err(Error::StaleRevision);
    }
    if let (Some(item), Some(turn)) = (&report.latest_prompt, &report.latest_prompt_turn) {
        crate::sessions::polling::record_prompt_turn(db, lead.session_key(), item, turn)?;
    }
    let presence = (steps.write)(
        tx,
        StoredReport {
            check,
            seen_at_ms: now,
        },
    )?;
    let db = &**tx;
    set_permission_pending(db, key, presence.permission_pending)?;
    let mut visible = !was_connected;
    let mut attention = Vec::new();
    if binds && let Some(turn) = &report.turn {
        attention.extend(permission_alert(db, &lead, turn.to_string())?);
    }
    if let Some(activity) = report.activity {
        let (phase, questions) = if presence.blocked {
            (Some("blocked"), true)
        } else {
            activity_columns(Some(activity))
        };
        let kind = if activity.has_questions && report.turn.is_some() {
            report
                .question_id
                .as_ref()
                .map(|question| (NotificationKind::AgentQuestion, question.to_string()))
        } else if activity.phase == SessionState::Failed {
            if let Some(turn) = &report.turn {
                let failed: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2 AND generation=?3 AND normal=0)",
                    params![key,turn.as_str(),report.generation], |row|row.get(0),
                )?;
                failed.then(|| (NotificationKind::AgentFailure, turn.to_string()))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((kind, event_ref)) = kind
            && let Some(id) = crate::notifications::record_agent_attention(
                db,
                lead.binding().identity().provider(),
                lead.target(),
                crate::notifications::Occurrence {
                    kind,
                    event_ref,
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

fn record_event(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    event: PresenceEvent,
) -> Result<(), Error> {
    ensure_lead(tx, &lead)?;
    if let PresenceEvent::Disconnected { generation } = event {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        return Ok(());
    }
    // The agent runs this hook as a command from the running session, and a hook that fails
    // is not sent again, so the event shows the session present and is accepted until the
    // presence counts as gone.
    if presence_now(tx, &lead, false)?.is_none() {
        return Err(Error::Unavailable);
    }
    // A message the agent began or finished displaying shows in the session's history.
    crate::events::record(
        tx,
        &[ResourceKey::History(Some(lead.session_key().clone()))],
    )?;
    Ok(())
}

/// A permission prompt the agent reports. While the presence is live, its stored turn is the
/// one running; while it is unknown, that turn may be out of date, so the agent stores the
/// prompt unbound and shows the session blocked now, and the presence's next report binds it to
/// the turn and step it names and raises the alert for that turn.
fn record_permission(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    write: AgentWrite<PermissionChange, PermissionPresence>,
) -> Result<(), Error> {
    ensure_lead(tx, &lead)?;
    let key = lead.session_key().as_str();
    let Some(presence) = presence_now(tx, &lead, true)? else {
        return Err(Error::Unavailable);
    };
    if !presence.live {
        if let PermissionChange::Unbound = write(tx, presence)? {
            set_permission_pending(tx, key, true)?;
            record_session_state(tx, key, Some("blocked"), true)?;
            affected(tx, &lead)?;
        }
        return Ok(());
    }
    let Some(active) = presence.running_turn.clone() else {
        return Err(Error::Unavailable);
    };
    if let PermissionChange::Bound = write(tx, presence)? {
        set_permission_pending(tx, key, true)?;
        record_session_state(tx, key, Some("blocked"), true)?;
        if let Some(event) = permission_alert(tx, &lead, active)? {
            crate::notifications::publish(tx, &[event])?;
        }
        affected(tx, &lead)?;
    }
    Ok(())
}

/// Whether `lead`'s presence that is not gone is live, the turn it runs while the session is
/// working or blocked and the step it last reported, and, with `turn_end`, whether that turn
/// already ended; `None` when it is gone or was never stored.
fn presence_now(
    db: &Connection,
    lead: &LeadTarget,
    turn_end: bool,
) -> Result<Option<PermissionPresence>, Error> {
    Ok(db
        .query_row(
            "SELECT reviewq_presence_live(p.seen_at_ms),
               CASE WHEN s.state IN ('working','blocked') THEN p.turn_id END, p.turn_step,
               CASE WHEN ?2 AND s.state IN ('working','blocked') THEN EXISTS(SELECT 1
                 FROM session_turns t WHERE t.session_key=p.session_key AND t.turn_id=p.turn_id)
               END
             FROM session_presence p JOIN sessions s USING(session_key)
             WHERE p.session_key=?1 AND NOT reviewq_presence_gone(p.seen_at_ms)",
            params![lead.session_key().as_str(), turn_end],
            |row| {
                Ok(PermissionPresence {
                    live: row.get(0)?,
                    running_turn: row.get(1)?,
                    turn_step: row.get(2)?,
                    running_turn_ended: row.get::<_, Option<bool>>(3)?.unwrap_or(false),
                })
            },
        )
        .optional()?)
}

/// Raises the alert that `lead`'s session waits on permission in `turn`, once per turn.
fn permission_alert(
    db: &Connection,
    lead: &LeadTarget,
    turn: String,
) -> Result<Option<NotificationId>, Error> {
    let occurrence = crate::notifications::Occurrence {
        kind: NotificationKind::AgentPermission,
        event_ref: turn,
        at_ms: Some(unix_millis().ok_or(Error::Internal)?),
        desktop_episode: None,
        label: None,
    };
    crate::notifications::record_agent_attention(
        db,
        lead.binding().identity().provider(),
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
