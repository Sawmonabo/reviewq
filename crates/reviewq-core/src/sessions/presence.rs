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

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{InputId, NotificationId, RunId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

pub use facts::{PresenceGeneration, ProofFacts, StoredPresence, proof_facts, stored_presence};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::AgentProvider;
use crate::providers::agents::services::{AgentStore, Presence};
use crate::queue;
use crate::sessions::interrupt::{self, InterruptClaim, InterruptGuard, StopKey, StopReport};
use crate::sessions::linking::{allow_target, ensure_lead};
use crate::sessions::session_state::{activity_columns, record_session_state};
use crate::sessions::turns::record_turn;
use crate::sessions::{SessionActivity, SessionState, Sessions, TurnResult};
use crate::{Core, Error};
use facts::{OpenPresences, open_presences};

mod facts;
pub(crate) mod watch;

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
    /// The plugin's report on a stop it was named, which it repeats until a reply no longer
    /// names that stop.
    pub stop: Option<StopReport>,
}

pub struct PresenceReply {
    pub label: String,
    /// The open stop this presence is named, which its plugin stops, with the guard an agent
    /// sends its own stop again with.
    pub interrupt: Option<InterruptGuard>,
    /// The report refused the named stop: the plugin could not stop the turn itself.
    pub refused: bool,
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

/// What a report's write gives: the reply, or the report's refusal; the stops it marked over,
/// which go to the settling task once it commits; and whether the session still has an open
/// stop of an agent launched as a job, as far as the write read.
struct Reported {
    reply: Result<Snapshot<StoredReply>, Error>,
    marked: Vec<StopKey>,
    open: bool,
}

/// The reply a report's write answers.
struct StoredReply {
    label: String,
    interrupt: Option<InterruptClaim>,
    refused: bool,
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
            let marked = core
                .store()
                .write(move |tx| {
                    let mut marked = Vec::new();
                    for presence in &silent {
                        marked.extend(store_ended(
                            tx,
                            &presence.run,
                            &presence.session,
                            &presence.generation,
                            true,
                        )?);
                    }
                    Ok::<_, Error>(marked)
                })
                .await?;
            core.settle_marked_stops(marked);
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
            let marked = self
                .store()
                .write(move |tx| {
                    let now = unix_millis().ok_or(Error::Internal)?;
                    let (generation, turn) = (result.generation.clone(), result.turn.clone());
                    let normal = result.normal;
                    record_turn(tx, &lead, result, write)?;
                    // Every recorded end of a pressed turn ends its stop, or marks it over.
                    interrupt::end_ended_turn(tx, &lead, &generation, &turn, normal, now)
                })
                .await?;
            self.settle_stops_after_turn(marked);
            Ok(())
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
            let marked = self
                .store()
                .write(move |tx| {
                    process_proved_gone(tx, &presence.run, &presence.session, &presence.generation)
                })
                .await?;
            self.settle_marked_stops(marked);
            Ok(())
        })
    }

    fn event(&self, lead: LeadTarget, event: PresenceEvent) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let marked = self
                .store()
                .write(move |tx| record_event(tx, lead, event))
                .await?;
            self.settle_marked_stops(marked);
            Ok(())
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
            let stops = &self.0.sessions.stops;
            let session = lead.session_key().clone();
            // A session with no open stop runs no statement for stops.
            let listed = stops.holds(&session);
            let open = report.stop.is_some() || listed.is_some();
            let Reported {
                reply,
                marked,
                open,
            } = self
                .store()
                .write(move |tx| heartbeat(tx, lead, reports_presence, report, steps, open))
                .await?;
            match (listed, open) {
                (Some(read), false) => stops.remove(&session, read),
                (None, true) => stops.add(session),
                _ => {}
            }
            self.settle_marked_stops(marked);
            let Snapshot { value, cursor } = reply?;
            Ok(Snapshot {
                value: PresenceReply {
                    label: value.label,
                    interrupt: value.interrupt.map(|claim| self.interrupt_guard(claim)),
                    refused: value.refused,
                },
                cursor,
            })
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
    open: bool,
) -> Result<Reported, Error> {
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
    let mut marked = Vec::new();
    // A stored presence whose process is proven dead ends now, and no longer shows. A report
    // of its own generation, as from a helper that outlived the process, is refused; another
    // generation takes the session over at once.
    if check.dead
        && let Some(generation) = &generation
    {
        marked = process_proved_gone(tx, lead.run_id(), lead.session_key(), generation)?;
        if *generation == report.generation {
            return Ok(Reported {
                reply: Err(Error::StaleRevision),
                marked,
                open,
            });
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
    let (mut interrupt, mut refused, mut open) = (None, false, open);
    if open {
        // ReviewQ's own records of the stops of this session: another generation took
        // it over, so the stops of the one it replaced are over; the report on a stop it was
        // named; and the turn it runs, which ends its stops of other turns.
        let took_over = generation
            .as_ref()
            .is_some_and(|stored| *stored != report.generation);
        marked.extend(interrupt::mark_replaced(
            tx,
            lead.run_id(),
            lead.session_key(),
            &report.generation,
            took_over,
            now,
        )?);
        if let Some(stop) = &report.stop {
            refused = interrupt::record_stop_report(tx, &lead, &report.generation, stop)?;
        }
        if let Some(turn) = &report.turn {
            interrupt::end_other_turns(tx, &lead, &report.generation, turn)?;
        }
        (interrupt, open) = interrupt::named_stop(tx, &lead, &report.generation)?;
    }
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
    Ok(Reported {
        reply: Ok(snapshot(
            tx,
            StoredReply {
                label,
                interrupt,
                refused,
            },
        )?),
        marked,
        open,
    })
}

fn record_event(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    event: PresenceEvent,
) -> Result<Vec<StopKey>, Error> {
    ensure_lead(tx, &lead)?;
    if let PresenceEvent::Disconnected { generation } = event {
        return store_ended(tx, lead.run_id(), lead.session_key(), &generation, false);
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
    Ok(Vec::new())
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

/// Records that the process of the presence `generation` of `session` in `run` is proved gone:
/// it stores that presence as ended, as `store_ended` does, and ends `interrupted` each open
/// stop it held, unless a report already ended it, then announces what changed. Every place
/// that proves the process gone calls it. Answers the stops written before ReviewQ kept a
/// generation, which it marks over for the settling task.
pub(crate) fn process_proved_gone(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
) -> Result<Vec<StopKey>, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    let changed = tx.execute(
        "UPDATE session_presence SET seen_at_ms=0 WHERE session_key=?1 AND generation=?2
           AND seen_at_ms<>0",
        params![session.as_str(), generation],
    )?;
    let (stopped, marked) = interrupt::end_dead_generation(tx, run, session, generation, now)?;
    if changed != 0 || stopped {
        announce(tx, run, session)?;
    }
    Ok(marked)
}

/// Stores `generation` of the presence of `session` as ended, which counts as gone at once,
/// marks over the open stops it held, and announces the change. A presence that said it
/// disconnected is ended as it is; with `if_silent`, as the tick ends presences that went
/// silent, only while it still counts as gone, because a report may have landed since the tick
/// read it. The next report of the same generation makes it live again, and a different
/// generation may take it over at once. Answers the stops it marked over.
fn store_ended(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    if_silent: bool,
) -> Result<Vec<StopKey>, Error> {
    let changed = tx.execute(
        "UPDATE session_presence SET seen_at_ms=0 WHERE session_key=?1 AND generation=?2
           AND seen_at_ms<>0 AND (?3=0 OR reviewq_presence_gone(seen_at_ms))",
        params![session.as_str(), generation, if_silent],
    )?;
    if changed == 0 {
        return Ok(Vec::new());
    }
    let now = unix_millis().ok_or(Error::Internal)?;
    let marked = interrupt::mark_over(tx, run, session, generation, now)?;
    announce(tx, run, session)?;
    Ok(marked)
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
