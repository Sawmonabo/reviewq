//! Interrupting a lead's running turn: the turn an interrupt would stop, the claim that one
//! interrupt owns that turn, the check right before the agent is asked to stop, and the
//! recorded result.

use reviewq_protocol::api::sessions::InterruptOutcome;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use reviewq_protocol::labelled;
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::rows::parse;
use crate::sessions::Sessions;
use crate::sessions::linking::allow_target;
use crate::sessions::recovery::{cancel_interrupted, emit};
use crate::{Core, Error};

labelled!(InterruptState { Reserved=>"reserved", Interrupted=>"interrupted", Deferred=>"deferred", Rejected=>"rejected", Uncertain=>"uncertain" });

#[derive(Clone)]
pub struct InterruptClaim {
    pub target: LeadTarget,
    pub job: Option<String>,
    pub turn: TurnId,
    pub state: InterruptState,
    pub acquired: bool,
    pub cursor: EventCursor,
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

    /// `Conflict` unless the claim still holds the reserved turn of the run's current lead.
    pub async fn check(&self) -> Result<(), Error> {
        let claim = self.claim.clone();
        self.core.store().read(move |db| check(db, &claim)).await
    }
}

impl Sessions<'_> {
    /// The turn an interrupt of the lead `session` of `run` would stop. The lead's agent is
    /// asked only while sends are allowed and it has its program; otherwise there is none.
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
                    agent.interrupts().interruptible_turn(lead, running).await?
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

    /// Interrupts the lead's turn `expected`. An acquired claim asks the lead's agent to stop
    /// it when the agent has its program, and records what it answered, or `Deferred`. A
    /// claim that waits on an earlier attempt is recorded `Interrupted` once the agent shows
    /// the turn stopped. Each entry checks that sends are allowed before it calls this.
    pub async fn interrupt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        expected: TurnId,
    ) -> Result<Snapshot<InterruptOutcome>, Error> {
        actor.require_operator()?;
        let claim = self
            .core
            .store()
            .write(move |tx| claim(tx, actor, run, session, expected))
            .await?;
        // Nothing between the claim and its record fails: an agent the registry cannot give
        // is one without its program.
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
            .map(|registered| registered.provider.as_ref())
            .filter(|agent| agent.has_program())
            .map(|agent| agent.interrupts());
        let state = if claim.acquired {
            let observed = match agent {
                Some(agent) => agent
                    .interrupt(InterruptGuard {
                        core: self.core.clone(),
                        claim: claim.clone(),
                    })
                    .await
                    .unwrap_or(InterruptState::Deferred),
                None => InterruptState::Deferred,
            };
            self.finish_interrupt(claim, observed).await?
        } else if matches!(
            claim.state,
            InterruptState::Uncertain | InterruptState::Reserved
        ) && match agent {
            Some(agent) => agent
                .observe_interrupt(claim.clone())
                .await
                .unwrap_or(false),
            None => false,
        } {
            self.finish_interrupt(claim, InterruptState::Interrupted)
                .await?
        } else {
            Snapshot {
                value: claim.state,
                cursor: claim.cursor,
            }
        };
        Ok(Snapshot {
            value: match state.value {
                InterruptState::Interrupted => InterruptOutcome::Interrupted,
                InterruptState::Rejected => InterruptOutcome::Rejected,
                InterruptState::Deferred => InterruptOutcome::Deferred,
                _ => InterruptOutcome::Uncertain,
            },
            cursor: state.cursor,
        })
    }

    /// Records `state` for the claimed turn. With no row changed, the stored state answers
    /// when it is `state`, else `Conflict`.
    async fn finish_interrupt(
        &self,
        claim: InterruptClaim,
        state: InterruptState,
    ) -> Result<Snapshot<InterruptState>, Error> {
        self.core.store().write(move |tx| {
            if state==InterruptState::Reserved || !claim.acquired && state!=InterruptState::Interrupted {
                return Err(Error::Conflict);
            }
            let changed = tx.execute(
                "UPDATE interrupts SET state=?4 WHERE run_id=?1
                 AND lead_session_key=?2 AND agent_turn_id=?3 AND state IN ('reserved','uncertain')
                 AND agent_job_id IS ?5",
                params![
                    claim.target.run_id().as_str(),
                    claim.target.session_key().as_str(),
                    claim.turn.as_str(),
                    state.to_string(),
                    claim.job,
                ],
            )?;
            if changed!=1 {
                let current:String=tx.query_row(
                    "SELECT state FROM interrupts WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
                    params![claim.target.run_id().as_str(),claim.target.session_key().as_str(),claim.turn.as_str()],|row|row.get(0),
                )?;
                if current!=state.to_string() {return Err(Error::Conflict);}
            } else {
                emit(tx,&claim.target)?;
            }
            snapshot(tx, state)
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
    let prior: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT state,agent_job_id FROM interrupts
         WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
            params![run.as_str(), session.as_str(), turn.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let state = prior
        .as_ref()
        .map(|(state, _)| parse::<InterruptState>(state))
        .transpose()?;
    if prior.is_some_and(|(_, prior_job)| prior_job != job) {
        return Err(Error::Conflict);
    }
    let acquired = state.is_none_or(|state| state == InterruptState::Deferred);
    let state = if acquired {
        if job.is_some() {
            require_running_turn(db, &target, &turn)?;
        }
        db.execute(
            "INSERT INTO interrupts(run_id,lead_session_key,agent_turn_id,agent_job_id,state)
             VALUES(?1,?2,?3,?4,'reserved')
             ON CONFLICT(run_id,lead_session_key,agent_turn_id) DO UPDATE SET state='reserved'",
            params![run.as_str(), session.as_str(), turn.as_str(), job],
        )?;
        InterruptState::Reserved
    } else {
        state.ok_or(Error::Internal)?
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
    })
}

fn check(db: &Connection, claim: &InterruptClaim) -> Result<(), Error> {
    let current = scoped(
        db,
        &Actor::local_operator(),
        claim.target.run_id(),
        claim.target.session_key(),
    )?;
    if current != claim.target
        || crate::launch::interrupt_job(db, &current)? != claim.job
        || !claim.acquired
    {
        return Err(Error::Conflict);
    }
    let reserved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM interrupts WHERE run_id=?1 AND lead_session_key=?2
         AND agent_turn_id=?3 AND agent_job_id IS ?4 AND state='reserved')",
        params![
            current.run_id().as_str(),
            current.session_key().as_str(),
            claim.turn.as_str(),
            claim.job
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
