//! Interrupting a lead's running turn: the claim that one interrupt owns that turn, the
//! check right before the agent is asked to stop, and the recorded result.

use std::sync::Arc;

use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use reviewq_protocol::labelled;
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::actor::Actor;
use crate::queue;
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::linking::allow_target;
use crate::sessions::recovery::{ManagedInterruptTarget, RecoveryStore, cancel_interrupted, emit};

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

pub struct InterruptGuard {
    store: Arc<dyn RecoveryStore>,
    claim: InterruptClaim,
}

impl InterruptGuard {
    pub fn new(store: Arc<dyn RecoveryStore>, claim: InterruptClaim) -> Self {
        Self { store, claim }
    }

    pub fn claim(&self) -> &InterruptClaim {
        &self.claim
    }

    pub async fn check(&self) -> Result<(), crate::Error> {
        self.store.check_interrupt(self.claim.clone()).await
    }
}

pub(in crate::sessions) fn target(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<Option<ManagedInterruptTarget>, Error> {
    let lead = scoped(db, actor, run, session)?;
    match managed_job(db, &lead) {
        Ok(None) => Ok(Some(ManagedInterruptTarget::Codex(lead))),
        Ok(Some(_)) => Ok(fresh_claude_turn(db, &lead)?.map(ManagedInterruptTarget::Claude)),
        Err(Error::Forbidden) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(in crate::sessions) fn claim(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    turn: TurnId,
) -> Result<InterruptClaim, Error> {
    let db = &**tx;
    let target = scoped(db, &actor, &run, &session)?;
    let job = managed_job(db, &target)?;
    let prior: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT state,native_job_id FROM managed_interrupts
         WHERE run_id=?1 AND lead_session_key=?2 AND native_turn_id=?3",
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
            active_claude_turn(db, &target, &turn)?;
        }
        db.execute(
            "INSERT INTO managed_interrupts(run_id,lead_session_key,native_turn_id,native_job_id,state,updated_at_ms)
             VALUES(?1,?2,?3,?4,'reserved',?5)
             ON CONFLICT(run_id,lead_session_key,native_turn_id)
               DO UPDATE SET state='reserved',updated_at_ms=excluded.updated_at_ms",
            params![run.as_str(), session.as_str(), turn.as_str(), job, unix_millis().ok_or(Error::Internal)?],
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

pub(in crate::sessions) fn check(db: &Connection, claim: &InterruptClaim) -> Result<(), Error> {
    let current = scoped(
        db,
        &Actor::local_operator(),
        claim.target.run_id(),
        claim.target.session_key(),
    )?;
    if current != claim.target || managed_job(db, &current)? != claim.job || !claim.acquired {
        return Err(Error::Conflict);
    }
    let reserved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_interrupts WHERE run_id=?1 AND lead_session_key=?2
         AND native_turn_id=?3 AND native_job_id IS ?4 AND state='reserved')",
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
        active_claude_turn(db, &current, &claim.turn)?;
    }
    Ok(())
}

fn scoped(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<LeadTarget, Error> {
    let target = queue::lead_for_run(db, run)?.ok_or(Error::NotFound)?;
    if target.session_key() != session {
        return Err(Error::NotFound);
    }
    allow_target(db, actor, &target)?;
    Ok(target)
}

fn managed_job(db: &Connection, target: &LeadTarget) -> Result<Option<String>, Error> {
    let address = target.binding().identity();
    let (count, distinct_jobs, job): (i64, i64, Option<String>) = db.query_row(
        "SELECT count(*),count(DISTINCT native_job_id),min(native_job_id) FROM launch_attempts
         WHERE run_id=?1 AND session_key=?2 AND provider=?3 AND native_id=?4
           AND state IN ('pending','confirmed','uncertain')",
        params![
            target.run_id().as_str(),
            target.session_key().as_str(),
            address.provider().as_str(),
            address.native_id().as_str()
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    match (address.provider(), count, distinct_jobs, job) {
        (HostProvider::Codex, count, 0, None) if count > 0 => Ok(None),
        (HostProvider::Claude, _, 1, Some(job))
            if !job.is_empty()
                && job.len() <= 64
                && job.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Ok(Some(job))
        }
        _ => Err(Error::Forbidden),
    }
}

fn active_claude_turn(db: &Connection, target: &LeadTarget, turn: &TurnId) -> Result<(), Error> {
    if fresh_claude_turn(db, target)?.as_ref() == Some(turn) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

fn fresh_claude_turn(db: &Connection, target: &LeadTarget) -> Result<Option<TurnId>, Error> {
    let turn: Option<String> = db
        .query_row(
            "SELECT c.turn_id FROM claude_companions c JOIN sessions s USING(session_key)
         WHERE s.run_id=?1 AND c.session_key=?2 AND c.turn_id IS NOT NULL
           AND reviewq_companion_live(c.seen_at_ms)
           AND s.host_activity IN ('working','blocked')
           AND NOT EXISTS(SELECT 1 FROM claude_turns t
             WHERE t.session_key=c.session_key AND t.turn_id=c.turn_id)",
            params![target.run_id().as_str(), target.session_key().as_str()],
            |row| row.get(0),
        )
        .optional()?;
    turn.as_deref().map(parse).transpose()
}
