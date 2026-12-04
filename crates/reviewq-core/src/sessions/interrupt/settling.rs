//! The stops the settling task reads: an open stop of an agent without a job is checked at the
//! task's pace until the agent's record ends it, and an open stop of an agent launched as a job
//! that ReviewQ's own record marked over gets one read of the agent's job list. A restart hands
//! over every such stop, and marks over each stop whose presence ended while ReviewQ was
//! stopped.

use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use reviewq_store::events::head;
use reviewq_utils::clock::unix_millis;
use rusqlite::{OptionalExtension, params};
use tokio::time::Instant;

use super::{InterruptClaim, InterruptState, ends};
use crate::actor::Actor;
use crate::rows::parse;
use crate::settling::{Next, OpenRow};
use crate::transcripts::TranscriptSession;
use crate::{Core, Error};

/// The wait before the settling task first checks a stop the press left open.
const FIRST_CHECK: Duration = Duration::from_secs(1);
/// The wait before the job-list read of a stop whose turn ended in another way: a plugin that
/// stopped the turn itself reports so in a heartbeat sent at once, and then every 5 s.
const REPORT_WAIT: Duration = Duration::from_secs(5);

/// The stop of one turn of a run's lead.
#[derive(Clone)]
pub(crate) struct StopKey {
    pub(crate) run: RunId,
    pub(crate) session: SessionKey,
    pub(crate) turn: TurnId,
}

impl StopKey {
    pub(crate) fn of(claim: &InterruptClaim) -> Self {
        Self {
            run: claim.target.run_id().clone(),
            session: claim.target.session_key().clone(),
            turn: claim.turn.clone(),
        }
    }
}

/// An open stop, read once each time it is due.
struct StopRow(StopKey);

impl OpenRow for StopRow {
    fn read(self: Box<Self>, core: Core) -> BoxFuture<'static, Next> {
        Box::pin(async move {
            match settle(&core, &self.0).await {
                Ok(true) => Next::Settled,
                Ok(false) | Err(_) => Next::Again(self),
            }
        })
    }
}

impl Core {
    /// Hands the stop `key`, open after its press, to the settling task.
    pub(crate) fn settle_stop_later(&self, key: StopKey) {
        self.settle_later(Box::new(StopRow(key)), Instant::now() + FIRST_CHECK);
    }

    /// Hands the stops whose turn's recorded end marked them over to the settling task, once
    /// the write that marked them committed, for a read after the plugin's report could land.
    pub(crate) fn settle_stops_after_turn(&self, marked: Vec<StopKey>) {
        for key in marked {
            self.settle_later(Box::new(StopRow(key)), Instant::now() + REPORT_WAIT);
        }
    }

    /// Hands the stops one of ReviewQ's own records marked over to the settling task, once the
    /// write that marked them committed.
    pub(crate) fn settle_marked_stops(&self, marked: Vec<StopKey>) {
        for key in marked {
            self.settle_later(Box::new(StopRow(key)), Instant::now());
        }
    }
}

/// Hands every open stop with work to the settling task after a restart: each of an agent
/// without a job, and each of an agent launched as a job that is marked over, or whose
/// presence ended or was taken over meanwhile, which it marks over now. The sessions with an
/// open stop of an agent launched as a job read their stops again at their next report.
pub(crate) async fn load_open_stops(core: &Core) {
    let found = core
        .store()
        .write(|tx| {
            let now = unix_millis().ok_or(Error::Internal)?;
            let mut query = tx.prepare_cached(
                "SELECT i.run_id, i.lead_session_key, i.agent_turn_id,
                   i.agent_job_id IS NOT NULL, i.check_at_ms IS NOT NULL,
                   i.agent_job_id IS NOT NULL AND i.check_at_ms IS NULL AND (p.session_key IS NULL
                     OR p.seen_at_ms=0 OR p.generation IS NOT i.presence_generation
                       AND i.presence_generation IS NOT NULL)
                 FROM interrupts i LEFT JOIN session_presence p
                   ON p.session_key=i.lead_session_key
                 WHERE i.state=?1",
            )?;
            let rows = query
                .query_map([InterruptState::Reserved.as_str()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, bool>(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(query);
            let (mut due, mut sessions) = (Vec::new(), Vec::new());
            for (run, session, turn, job, marked, ended) in rows {
                let key = StopKey {
                    run: parse(&run)?,
                    session: parse(&session)?,
                    turn: parse(&turn)?,
                };
                if ended {
                    tx.execute(
                        "UPDATE interrupts SET check_at_ms=?4 WHERE run_id=?1
                           AND lead_session_key=?2 AND agent_turn_id=?3",
                        params![run, session, turn, now],
                    )?;
                }
                if job {
                    sessions.push(key.session.clone());
                }
                if !job || marked || ended {
                    due.push(key);
                }
            }
            Ok::<_, Error>((due, sessions))
        })
        .await;
    let Ok((due, sessions)) = found else {
        return;
    };
    for session in sessions {
        core.0.sessions.stops.add(session);
    }
    core.settle_marked_stops(due);
}

/// Reads the stop `key` once: the agent's check of a stop without a job, or one read of the
/// job list for a stop marked over, and records its end. Answers whether it is no longer
/// open; a stop of an agent launched as a job that is not marked over waits for a report.
async fn settle(core: &Core, key: &StopKey) -> Result<bool, Error> {
    let lookup = key.clone();
    let stored = core
        .store()
        .read(move |db| {
            // Due: open, and either without a job or marked over.
            let row: Option<(bool, Option<String>, Option<String>)> = db
                .query_row(
                    "SELECT state=?4 AND (agent_job_id IS NULL OR check_at_ms IS NOT NULL),
                       agent_job_id, presence_generation FROM interrupts
                     WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
                    params![
                        lookup.run.as_str(),
                        lookup.session.as_str(),
                        lookup.turn.as_str(),
                        InterruptState::Reserved.as_str()
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((true, job, generation)) = row else {
                return Ok(None);
            };
            let Some(lead) = crate::sessions::lead_for_run(db, &lookup.run)?
                .filter(|lead| lead.session_key() == &lookup.session)
            else {
                return Ok(Some((None, job)));
            };
            let session = crate::transcripts::session::load(
                db,
                &Actor::local_operator(),
                lookup.run.clone(),
                lookup.session.clone(),
            )?;
            let claim = InterruptClaim {
                target: lead,
                job: job.clone(),
                turn: lookup.turn.clone(),
                state: InterruptState::Reserved,
                acquired: false,
                cursor: EventCursor::try_from(head(db)?).map_err(|_| Error::Internal)?,
                generation,
            };
            Ok::<_, Error>(Some((Some((claim, session)), job)))
        })
        .await?;
    let Some((open, job)) = stored else {
        return Ok(true);
    };
    let key = key.clone();
    let Some((claim, session)) = open else {
        // The session no longer leads its run, so its turn no longer runs for ReviewQ.
        core.store()
            .write(move |tx| {
                let changed = tx.execute(
                    "UPDATE interrupts SET state=?4, check_at_ms=NULL WHERE run_id=?1
                       AND lead_session_key=?2 AND agent_turn_id=?3 AND state=?5",
                    params![
                        key.run.as_str(),
                        key.session.as_str(),
                        key.turn.as_str(),
                        InterruptState::Rejected.as_str(),
                        InterruptState::Reserved.as_str()
                    ],
                )?;
                if changed != 0 {
                    ends::announce_run(tx, &key.run)?;
                }
                Ok::<_, Error>(())
            })
            .await?;
        return Ok(true);
    };
    let lead = claim.target.clone();
    let Some(state) = check(core, claim, session, job.is_some()).await else {
        return Ok(false);
    };
    core.store()
        .write(move |tx| ends::finish(tx, &lead, &key, job.as_deref(), state))
        .await?;
    Ok(true)
}

/// The agent's check of the open stop `claim`: its end, or `None` to check again. A stop of an
/// agent launched as a job ends on this one read; an agent this installation does not have, or
/// has without its program, has no record to read, so its stop ends `rejected`. Before the
/// agents are built there is nothing to ask yet.
async fn check(
    core: &Core,
    claim: InterruptClaim,
    session: TranscriptSession,
    job: bool,
) -> Option<InterruptState> {
    let providers = core.providers().ok()?;
    let agent = providers
        .agents()
        .get(claim.target.binding().identity().provider())
        .ok()
        .map(|registered| registered.provider.clone())
        .filter(|agent| agent.has_program());
    let Some(agent) = agent else {
        return Some(InterruptState::Rejected);
    };
    match agent.interrupts().settle_interrupt(claim, session).await {
        Ok(Some(state)) => Some(state),
        Ok(None) | Err(_) if job => Some(InterruptState::Rejected),
        Ok(None) | Err(_) => None,
    }
}
