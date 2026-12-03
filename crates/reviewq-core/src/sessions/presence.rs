//! Presence: whether a session's agent is running and reachable, from its heartbeats and
//! the events it reports, and the end of a presence that went silent or whose process died.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, RunId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::services::Presence;
use crate::queue;
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::linking::{allow_target, ensure_lead};
use crate::sessions::turns::record_turn;
use crate::sessions::{
    ClaudeHeartbeat, ClaudeHeartbeatResult, ClaudeTurnResult, ClaudeWorkflowContext, HostPhase,
};
use crate::sqlite::hosts::activity_columns;
use crate::sqlite::hosts::claude::{host, watch, workflow};
use crate::{Core, Error};

pub enum ClaudeClassicEvent {
    PermissionPending,
    /// Claude began or finished displaying a message, which the session's history shows.
    Display,
    Disconnected {
        generation: String,
    },
}

impl Core {
    /// Stores each Claude companion that counts as gone by silence, or whose trusted host
    /// process is proven dead, as ended, as a companion that reports disconnecting is, and
    /// announces each change. Reads first, and opens a write only when one is to end. The
    /// runtime calls it at startup and every `WATCH_TICK`, and it reads the watch each time
    /// even with no companion stored, so a longer gap between readings means ReviewQ was not
    /// running.
    pub async fn end_companions(&self) -> Result<(), Error> {
        self.0.companions.now();
        let ending = self
            .store()
            .read(|db| {
                let mut statement = db.prepare_cached(&format!(
                    "SELECT s.run_id, c.session_key, c.generation,
                       reviewq_companion_gone(c.seen_at_ms), {}
                     FROM claude_companions c JOIN sessions s USING(session_key)
                     WHERE c.seen_at_ms<>0
                       AND (c.host_trusted=1 OR reviewq_companion_gone(c.seen_at_ms))",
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

    fn record_claude_turn(
        &self,
        lead: LeadTarget,
        result: ClaudeTurnResult,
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
                    let lead = queue::lead_for_run(db, target.run_id())?.ok_or(Error::NotFound)?;
                    if lead.target() != &target {
                        return Err(Error::NotFound);
                    }
                    allow_target(db, &actor, &lead)?;
                    if lead.binding().identity().provider() != HostProvider::Claude {
                        return Ok(None);
                    }
                    // It tells the model the session is there, so it needs a live companion.
                    let fresh = db
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM claude_companions WHERE session_key=?1
                       AND reviewq_companion_live(seen_at_ms))",
                        )?
                        .query_row([target.session_key().as_str()], |row| row.get(0))?;
                    Ok(Some(fresh))
                })
                .await
        })
    }

    fn record_claude_classic(
        &self,
        lead: LeadTarget,
        event: crate::sessions::ClaudeClassicEvent,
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
                        "SELECT (SELECT proof_sha256 FROM claude_companions WHERE session_key=?1),
                           (SELECT reviewq_companion_gone(seen_at_ms) FROM claude_companions WHERE session_key=?1),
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

    fn record_claude_heartbeat(
        &self,
        lead: LeadTarget,
        observation: ClaudeHeartbeat,
    ) -> BoxFuture<'_, Result<Snapshot<ClaudeHeartbeatResult>, Error>> {
        Box::pin(async move {
            observation.validate()?;
            self.store()
                .write(move |tx| heartbeat(tx, lead, observation))
                .await?
        })
    }
}

/// Whether `lead`'s Claude companion is neither live nor gone.
pub(crate) fn presence_unknown(db: &Connection, lead: &LeadTarget) -> Result<bool, Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM claude_companions WHERE session_key=?1 AND {})",
        watch::unknown("seen_at_ms")
    );
    Ok(db
        .prepare_cached(&sql)?
        .query_row([lead.session_key().as_str()], |row| row.get(0))?)
}

fn heartbeat(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    observation: ClaudeHeartbeat,
) -> Result<Result<Snapshot<ClaudeHeartbeatResult>, Error>, Error> {
    let db = &**tx;
    let native = lead.binding().identity();
    if native.provider() != HostProvider::Claude
        || queue::lead_for_run(db, lead.run_id())?.as_ref() != Some(&lead)
    {
        return Err(Error::NotFound);
    }
    allow_target(db, &Actor::agent_session(native.clone()), &lead)?;
    let key = lead.session_key().as_str();
    let now = unix_millis().ok_or(Error::Internal)?;
    // A stored companion whose trusted host is proven dead ends now. A report of its own
    // generation, as from a helper that outlived the process, is refused; another generation
    // takes the session over at once.
    if let Some(generation) = host::dead_generation(db, key)? {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        if generation == observation.generation {
            return Ok(Err(Error::StaleRevision));
        }
    }
    let db = &**tx;
    // Whether the queue showed the companion, and whether this report binds a permission
    // prompt that arrived while the companion was unknown: to the turn it names when that turn
    // is still running, whatever its generation, since a newer generation that takes over
    // mid-turn was refused while the stored one was unknown and its prompt landed there. A
    // report with no turn or an ended one drops the prompt: a newer generation's first report
    // names none, so a prompt of the process it replaced is dropped.
    let turn = observation.turn.as_ref().map(|value| value.as_str());
    let (was_connected, binds): (bool, bool) = db
        .prepare_cached(
            "SELECT NOT reviewq_companion_gone(seen_at_ms), permission_unbound=1 AND ?2 IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM claude_turns WHERE session_key=?1 AND turn_id=?2)
             FROM claude_companions WHERE session_key=?1",
        )?
        .query_row(params![key, turn], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .unwrap_or((false, false));
    let (host_pid, host_start, host_boot, host_namespace) = host::params(observation.host.as_ref());
    let recorded = db.execute(
        &format!("INSERT INTO claude_companions(session_key,generation,sequence,seen_at_ms,turn_id,latest_prompt_id,model,effort,latest_prompt_turn_id,latest_prompt_manual,turn_step,
           host_pid,host_start,host_boot,host_namespace,host_since_ms,proof_sha256)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,CASE WHEN ?12 IS NULL THEN NULL ELSE ?4 END,?17)
         ON CONFLICT(session_key) DO UPDATE SET
            {},
            generation=excluded.generation, sequence=excluded.sequence, seen_at_ms=excluded.seen_at_ms,
            proof_sha256=excluded.proof_sha256,
            permission_turn_id=CASE
              WHEN ?16 THEN excluded.turn_id
              WHEN generation=excluded.generation AND turn_id IS excluded.turn_id
                AND coalesce(excluded.turn_step,-1)<=coalesce(permission_step,-1)
              THEN permission_turn_id ELSE NULL END,
            permission_step=CASE WHEN ?16 THEN excluded.turn_step ELSE permission_step END,
            permission_unbound=0,
            turn_step=excluded.turn_step,
            turn_id=excluded.turn_id, latest_prompt_id=excluded.latest_prompt_id,
            model=excluded.model,effort=excluded.effort,
            latest_prompt_turn_id=excluded.latest_prompt_turn_id,latest_prompt_manual=excluded.latest_prompt_manual
         WHERE (generation=excluded.generation AND proof_sha256=excluded.proof_sha256 AND sequence<excluded.sequence) OR
               (generation<>excluded.generation AND reviewq_companion_gone(seen_at_ms))", host::upsert()),
        params![key, observation.generation, observation.sequence as i64, now,
            observation.turn.as_ref().map(|value| value.as_str()),
            observation.latest_prompt.as_ref().map(|value| value.as_str()),
            observation.model, observation.effort,
            observation.latest_prompt_turn.as_ref().map(|value| value.as_str()),
            observation.latest_prompt_manual, observation.step.map(|value| value as i64),
            host_pid, host_start, host_boot, host_namespace, binds, observation.proof.as_slice()],
    )?;
    if recorded == 0 {
        return Err(Error::StaleRevision);
    }
    let mut visible = !was_connected;
    let mut attention = Vec::new();
    if binds && let Some(turn) = &observation.turn {
        attention.extend(permission_alert(db, &lead, turn.to_string())?);
    }
    if let Some(activity) = observation.activity {
        let permission: bool = db.query_row(
            "SELECT coalesce(permission_turn_id=turn_id,0) FROM claude_companions WHERE session_key=?1",
            [key], |row| row.get(0),
        )?;
        let (phase, questions) = if permission {
            (Some("blocked"), true)
        } else {
            activity_columns(Some(activity))
        };
        let kind = if activity.has_questions && observation.turn.is_some() {
            observation
                .question_id
                .as_ref()
                .map(|question| (NotificationKind::AgentQuestion, question.to_string()))
        } else if activity.phase == HostPhase::Failed {
            if let Some(turn) = &observation.turn {
                let failed: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM claude_turns WHERE session_key=?1 AND turn_id=?2 AND companion_generation=?3 AND normal=0)",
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
            && let Some(id) = crate::sqlite::notifications::native::insert(
                db,
                HostProvider::Claude,
                lead.target(),
                crate::notifications::NativeOccurrence {
                    kind,
                    native_ref,
                    at_ms: Some(now),
                    desktop_episode: None,
                },
            )?
        {
            attention.push(id);
        }
        visible |= crate::sqlite::hosts::record_activity(db, key, phase, questions)?;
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
    Ok(Ok(snapshot(tx, ClaudeHeartbeatResult { label })?))
}

fn record_classic(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    event: ClaudeClassicEvent,
) -> Result<(), Error> {
    let db = &**tx;
    ensure_lead(db, &lead)?;
    let key = lead.session_key().as_str();
    if let ClaudeClassicEvent::Disconnected { generation } = event {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        return Ok(());
    }
    // Claude runs this hook as a command from the running session, and a hook that fails is
    // not sent again, so the event shows the session present and is accepted until the
    // companion counts as gone. While the companion is live, its stored turn is the one
    // running; while it is unknown, that turn may be out of date.
    let companion: Option<(bool, Option<String>)> = db
        .query_row(
            "SELECT reviewq_companion_live(c.seen_at_ms),
               CASE WHEN s.host_activity IN ('working','blocked') THEN c.turn_id END
             FROM claude_companions c JOIN sessions s USING(session_key)
             WHERE c.session_key=?1 AND NOT reviewq_companion_gone(c.seen_at_ms)",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((live, active)) = companion else {
        return Err(Error::Unavailable);
    };
    if !live && matches!(event, ClaudeClassicEvent::PermissionPending) {
        // Stored unbound and shown as blocked now; the companion's next report binds it to the
        // turn and step it names and raises the alert for that turn.
        let changed = db.execute(
            "UPDATE claude_companions SET permission_unbound=1 WHERE session_key=?1 AND permission_unbound=0",
            [key],
        )?;
        if changed != 0 {
            crate::sqlite::hosts::record_activity(db, key, Some("blocked"), true)?;
            affected(tx, &lead)?;
        }
        return Ok(());
    }
    if matches!(event, ClaudeClassicEvent::Display) {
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
        ClaudeClassicEvent::PermissionPending => {
            let changed = db.execute(
                "UPDATE claude_companions SET permission_turn_id=?2,permission_step=turn_step,
                   permission_unbound=0
                 WHERE session_key=?1 AND permission_turn_id IS NOT ?2
                   AND NOT EXISTS(SELECT 1 FROM claude_turns WHERE session_key=?1 AND turn_id=?2)",
                params![key, active],
            )?;
            if changed != 0 {
                crate::sqlite::hosts::record_activity(db, key, Some("blocked"), true)?;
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
    };
    crate::sqlite::notifications::native::insert(
        db,
        crate::sessions::identity::HostProvider::Claude,
        lead.target(),
        occurrence,
    )
}

/// Stores `generation` of the companion of `session` as ended, which counts as gone at once,
/// and announces the change. A companion that said it disconnected is ended as it is; with
/// `if_silent`, as the tick ends companions that went silent, only while it still counts as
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
        "UPDATE claude_companions SET seen_at_ms=0 WHERE session_key=?1 AND generation=?2
           AND seen_at_ms<>0 AND (?3=0 OR reviewq_companion_gone(seen_at_ms))",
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
