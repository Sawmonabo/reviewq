//! Interrupting a lead's running turn: the turn an interrupt would stop, the claim that one
//! interrupt owns that turn, the check right before the agent is asked to stop, and the
//! recorded result.
//!
//! A stop is open (`reserved`) until the agent's own record, a proof that its process is gone,
//! or ReviewQ's own record that the turn is over ends it `interrupted` or `rejected`. No timer
//! ends a stop: a press answers at once, with the end or with a retryable refusal while the
//! stop is open, and any writer that learns the end records it.

use std::collections::HashSet;
use std::sync::Mutex;

use reviewq_protocol::api::sessions::InterruptOutcome;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use reviewq_protocol::labelled;
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::watch;

pub use ends::{StopReport, StoppedBy};
pub(crate) use ends::{
    end_dead_generation, end_ended_turn, end_other_turns, mark_over, mark_replaced, named_stop,
    record_stop_report,
};
pub(crate) use settling::{StopKey, load_open_stops};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::rows::parse;
use crate::sessions::Sessions;
use crate::sessions::linking::allow_target;
use crate::sessions::recovery::{cancel_interrupted, emit};
use crate::{Core, Error};

mod ends;
mod settling;
#[cfg(test)]
mod tests;

labelled!(InterruptState { Reserved=>"reserved", Interrupted=>"interrupted", Rejected=>"rejected" });

#[derive(Clone)]
pub struct InterruptClaim {
    pub target: LeadTarget,
    pub job: Option<String>,
    pub turn: TurnId,
    pub state: InterruptState,
    pub acquired: bool,
    pub cursor: EventCursor,
    /// The presence generation that held the turn when it was pressed, for an agent launched
    /// as a job; `None` for one without a job, and for a stop stored before ReviewQ kept it.
    pub generation: Option<String>,
}

/// The handle an agent gets with a claim, to check it again right before it stops the turn.
pub struct InterruptGuard {
    core: Core,
    claim: InterruptClaim,
}

impl InterruptGuard {
    pub fn claim(&self) -> &InterruptClaim {
        &self.claim
    }

    /// `Conflict` unless the stop is still open for the reserved turn of the run's current
    /// lead.
    pub async fn check(&self) -> Result<(), Error> {
        let claim = self.claim.clone();
        self.core.store().read(move |db| check(db, &claim)).await
    }
}

/// The sessions with an open stop of an agent launched as a job, which a presence report
/// reads the stops of, and the wake of a request held for a stop. A session is added once its
/// stop is written, and leaves once a report finds none open, so a report of a session with no
/// open stop runs no statement for stops.
pub(crate) struct OpenStops {
    listed: Mutex<Listed>,
    written: watch::Sender<u64>,
}

/// The listed sessions, and how many adds were made, which a removal compares with the count
/// its report read.
#[derive(Default)]
struct Listed {
    sessions: HashSet<SessionKey>,
    adds: u64,
}

impl OpenStops {
    pub(crate) fn new() -> Self {
        Self {
            listed: Mutex::new(Listed::default()),
            written: watch::Sender::new(0),
        }
    }

    /// The count of adds, when `session` is listed, for its removal.
    pub(crate) fn holds(&self, session: &SessionKey) -> Option<u64> {
        self.listed.lock().map_or(Some(0), |listed| {
            listed.sessions.contains(session).then_some(listed.adds)
        })
    }

    pub(crate) fn add(&self, session: SessionKey) {
        if let Ok(mut listed) = self.listed.lock() {
            listed.sessions.insert(session);
            listed.adds = listed.adds.wrapping_add(1);
        }
    }

    /// Lets `session` go once a report that read the count `read` found no stop open, unless
    /// an add was made since: its stop may have been written after the report's statement.
    pub(crate) fn remove(&self, session: &SessionKey, read: u64) {
        if let Ok(mut listed) = self.listed.lock()
            && listed.adds == read
        {
            listed.sessions.remove(session);
        }
    }

    /// Wakes every held request after a stop was written.
    fn written(&self) {
        self.written
            .send_modify(|count| *count = count.wrapping_add(1));
    }
}

impl Sessions<'_> {
    /// The turn an interrupt of the lead `session` of `run` would stop. The lead's agent is
    /// asked only while sends are allowed and it has its program; otherwise there is none. A
    /// turn already pressed is left out.
    pub async fn interrupt_target(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> Result<Snapshot<Option<TurnId>>, Error> {
        actor.require_operator()?;
        let Snapshot { value, cursor } = self
            .core
            .store()
            .read(move |db| snapshot(db, target(db, &actor, &run, &session)?))
            .await?;
        let turn = match value {
            Some((lead, running)) if self.core.sends_allowed() => {
                let agent = &self
                    .core
                    .providers()?
                    .agents()
                    .get(lead.binding().identity().provider())?
                    .provider;
                if agent.has_program() {
                    let turn = agent
                        .interrupts()
                        .interruptible_turn(lead.clone(), running)
                        .await?;
                    match turn {
                        Some(turn) => {
                            let pressed = (lead, turn.clone());
                            let pressed = self
                                .core
                                .store()
                                .read(move |db| was_pressed(db, &pressed.0, &pressed.1))
                                .await?;
                            (!pressed).then_some(turn)
                        }
                        None => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        Ok(Snapshot {
            value: turn,
            cursor,
        })
    }

    /// Interrupts the lead's turn `expected`. A new stop asks the lead's agent to stop it
    /// when the agent has its program; a press on a stop already written joins it. The answer
    /// comes at once: the stop's end, or `Busy`, which asks again, while it is open. Each
    /// entry checks that sends are allowed before it calls this.
    pub async fn interrupt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        expected: TurnId,
    ) -> Result<Snapshot<InterruptOutcome>, Error> {
        actor.require_operator()?;
        let stops = &self.core.0.sessions.stops;
        let claim = self
            .core
            .store()
            .write(move |tx| claim(tx, actor, run, session, expected))
            .await?;
        // Only the reports of an agent launched as a job read its stops.
        if claim.job.is_some() {
            stops.add(claim.target.session_key().clone());
        }
        let mut state = Snapshot {
            value: claim.state,
            cursor: claim.cursor,
        };
        if claim.acquired && claim.state == InterruptState::Reserved {
            // An agent the registry cannot give is one without its program.
            let agent = self
                .core
                .providers()
                .ok()
                .and_then(|providers| {
                    providers
                        .agents()
                        .get(claim.target.binding().identity().provider())
                        .ok()
                })
                .map(|registered| registered.provider.clone())
                .filter(|agent| agent.has_program());
            let ended = match &agent {
                Some(agent) => agent
                    .interrupts()
                    .interrupt(InterruptGuard {
                        core: self.core.clone(),
                        claim: claim.clone(),
                    })
                    .await
                    .unwrap_or(None),
                None => None,
            };
            // A request the plugin holds for this turn now finds the stop open.
            stops.written();
            if let Some(ended) = ended {
                let key = StopKey::of(&claim);
                let job = claim.job.clone();
                let target = claim.target.clone();
                state = self
                    .core
                    .store()
                    .write(move |tx| {
                        ends::finish(tx, &target, &key, job.as_deref(), ended)?;
                        snapshot(tx, stored_state(tx, &key)?)
                    })
                    .await?;
            } else if claim.job.is_none() {
                self.core.settle_stop_later(StopKey::of(&claim));
            }
        }
        match state.value {
            InterruptState::Interrupted => Ok(Snapshot {
                value: InterruptOutcome::Interrupted,
                cursor: state.cursor,
            }),
            InterruptState::Rejected => Ok(Snapshot {
                value: InterruptOutcome::Rejected,
                cursor: state.cursor,
            }),
            InterruptState::Reserved => Err(Error::Busy),
        }
    }
}

impl Core {
    /// A guard over the open stop `claim` names, for an agent that sends its stop again.
    pub(crate) fn interrupt_guard(&self, claim: InterruptClaim) -> InterruptGuard {
        InterruptGuard {
            core: self.clone(),
            claim,
        }
    }

    /// A receiver that changes each time a press writes a stop.
    pub fn stop_writes(&self) -> watch::Receiver<u64> {
        self.0.sessions.stops.written.subscribe()
    }

    /// Whether the stop of `turn` in `lead`'s session is open for the presence `generation`:
    /// written with that generation, or before ReviewQ kept one.
    pub async fn stop_open(
        &self,
        lead: LeadTarget,
        turn: TurnId,
        generation: String,
    ) -> Result<bool, Error> {
        self.store()
            .read(move |db| {
                Ok(db
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM interrupts WHERE run_id=?1
                           AND lead_session_key=?2 AND agent_turn_id=?3 AND state=?4
                           AND agent_job_id IS NOT NULL
                           AND (presence_generation=?5 OR presence_generation IS NULL))",
                    )?
                    .query_row(
                        params![
                            lead.run_id().as_str(),
                            lead.session_key().as_str(),
                            turn.as_str(),
                            InterruptState::Reserved.as_str(),
                            generation
                        ],
                        |row| row.get(0),
                    )?)
            })
            .await
    }
}

/// The lead in the actor's reach and the turn its presence shows running, when the launch
/// rule allows an interrupt: a launch confirmed by its turn has no job, and its running turn
/// is the agent's to tell; a launch confirmed by its job has the turn its plugin reported.
fn target(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<Option<(LeadTarget, Option<TurnId>)>, Error> {
    let lead = scoped(db, actor, run, session)?;
    match crate::launch::interrupt_job(db, &lead) {
        Ok(None) => Ok(Some((lead, None))),
        Ok(Some(_)) => {
            let running = running_turn(db, &lead)?;
            Ok(Some((lead, running)))
        }
        Err(Error::Forbidden) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `turn` of `lead`'s session has a stop, open or ended.
fn was_pressed(db: &Connection, lead: &LeadTarget, turn: &TurnId) -> Result<bool, Error> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM interrupts WHERE run_id=?1 AND lead_session_key=?2
               AND agent_turn_id=?3)",
        )?
        .query_row(
            params![
                lead.run_id().as_str(),
                lead.session_key().as_str(),
                turn.as_str()
            ],
            |row| row.get(0),
        )?)
}

/// Writes the stop of `turn`, or joins the one written. A new stop of an agent launched as a
/// job is `rejected` at once when its turn's end is already reported, and otherwise keeps the
/// presence generation that runs the turn; one of an agent without a job is checked by the
/// settling task from now.
fn claim(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    turn: TurnId,
) -> Result<InterruptClaim, Error> {
    let db = &**tx;
    let target = scoped(db, &actor, &run, &session)?;
    let job = crate::launch::interrupt_job(db, &target)?;
    let prior: Option<(String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT state,agent_job_id,presence_generation FROM interrupts
         WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
            params![run.as_str(), session.as_str(), turn.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (state, generation, acquired) = match prior {
        Some((_, prior_job, _)) if prior_job != job => return Err(Error::Conflict),
        Some((state, _, generation)) => (parse::<InterruptState>(&state)?, generation, false),
        None => {
            let (state, generation, check_at) = if job.is_none() {
                (InterruptState::Reserved, None, unix_millis())
            } else if turn_ended(db, &target, &turn)? {
                (InterruptState::Rejected, None, None)
            } else {
                require_running_turn(db, &target, &turn)?;
                let generation: Option<String> = db
                    .query_row(
                        "SELECT generation FROM session_presence WHERE session_key=?1",
                        [session.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                (InterruptState::Reserved, generation, None)
            };
            db.execute(
                "INSERT INTO interrupts(run_id,lead_session_key,agent_turn_id,agent_job_id,state,
                   check_at_ms,presence_generation)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    run.as_str(),
                    session.as_str(),
                    turn.as_str(),
                    job,
                    state.as_str(),
                    check_at,
                    generation
                ],
            )?;
            (state, generation, true)
        }
    };
    if job.is_none() {
        cancel_interrupted(db, &target, &turn)?;
    }
    if acquired {
        emit(tx, &target)?;
    }
    Ok(InterruptClaim {
        target,
        job,
        turn,
        state,
        acquired,
        cursor: EventCursor::try_from(head(tx)?).map_err(|_| Error::Internal)?,
        generation,
    })
}

fn check(db: &Connection, claim: &InterruptClaim) -> Result<(), Error> {
    let current = scoped(
        db,
        &Actor::local_operator(),
        claim.target.run_id(),
        claim.target.session_key(),
    )?;
    if current != claim.target || crate::launch::interrupt_job(db, &current)? != claim.job {
        return Err(Error::Conflict);
    }
    let reserved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM interrupts WHERE run_id=?1 AND lead_session_key=?2
         AND agent_turn_id=?3 AND agent_job_id IS ?4 AND state=?5)",
        params![
            current.run_id().as_str(),
            current.session_key().as_str(),
            claim.turn.as_str(),
            claim.job,
            InterruptState::Reserved.as_str()
        ],
        |row| row.get(0),
    )?;
    if !reserved {
        return Err(Error::Conflict);
    }
    if claim.job.is_some() {
        require_running_turn(db, &current, &claim.turn)?;
    }
    Ok(())
}

fn stored_state(db: &Connection, key: &StopKey) -> Result<InterruptState, Error> {
    let state: String = db.query_row(
        "SELECT state FROM interrupts WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
        params![key.run.as_str(), key.session.as_str(), key.turn.as_str()],
        |row| row.get(0),
    )?;
    parse(&state)
}

fn scoped(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<LeadTarget, Error> {
    let target = crate::sessions::lead_for_run(db, run)?.ok_or(Error::NotFound)?;
    if target.session_key() != session {
        return Err(Error::NotFound);
    }
    allow_target(db, actor, &target)?;
    Ok(target)
}

/// Whether the agent reported the end of `turn` of the lead's session.
fn turn_ended(db: &Connection, target: &LeadTarget, turn: &TurnId) -> Result<bool, Error> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2)",
        )?
        .query_row(
            params![target.session_key().as_str(), turn.as_str()],
            |row| row.get(0),
        )?)
}

/// `Conflict` unless `turn` is the turn the lead's session reports running.
fn require_running_turn(db: &Connection, target: &LeadTarget, turn: &TurnId) -> Result<(), Error> {
    if running_turn(db, target)?.as_ref() == Some(turn) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

/// The turn the lead's session reports running: its live presence names a turn that has not
/// ended while the session works or is blocked.
fn running_turn(db: &Connection, target: &LeadTarget) -> Result<Option<TurnId>, Error> {
    let turn: Option<String> = db
        .query_row(
            "SELECT c.turn_id FROM session_presence c JOIN sessions s USING(session_key)
         WHERE s.run_id=?1 AND c.session_key=?2 AND c.turn_id IS NOT NULL
           AND reviewq_presence_live(c.seen_at_ms)
           AND s.state IN ('working','blocked')
           AND NOT EXISTS(SELECT 1 FROM session_turns t
             WHERE t.session_key=c.session_key AND t.turn_id=c.turn_id)",
            params![target.run_id().as_str(), target.session_key().as_str()],
            |row| row.get(0),
        )
        .optional()?;
    turn.as_deref().map(parse).transpose()
}
