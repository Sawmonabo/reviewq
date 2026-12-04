//! The writes that end an open stop, which any writer makes in the write that stores what it
//! learned: the agent's own record, a report of the plugin that was named the stop, a proof
//! that the process holding the turn is gone, or ReviewQ's own record that the turn is over.
//! Each moves only an open stop, so the first record stands.

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use rusqlite::{Connection, OptionalExtension, params};

use super::{InterruptClaim, InterruptState, StopKey};
use crate::Error;
use crate::providers::agents::identity::LeadTarget;
use crate::rows::parse;
use crate::sessions::recovery::emit;

/// A report of how a stop the plugin was named ended in its session.
pub struct StopReport {
    pub turn: TurnId,
    pub end: StoppedBy,
}

/// What the plugin's report on a stop says.
#[derive(Clone, Copy)]
pub enum StoppedBy {
    /// The turn's own stop worked.
    Stop,
    /// The turn ended in another way, or was not running.
    TurnEnd,
    /// The plugin could not stop the turn itself, so ReviewQ sends its own stop again.
    Refusal,
}

/// Ends the open stop `key` as `state`, while it is open with the job `job`, and announces it.
/// Answers whether it ended now.
pub(crate) fn finish(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    key: &StopKey,
    job: Option<&str>,
    state: InterruptState,
) -> Result<bool, Error> {
    let changed = tx
        .prepare_cached(
            "UPDATE interrupts SET state=?4, check_at_ms=NULL WHERE run_id=?1
               AND lead_session_key=?2 AND agent_turn_id=?3 AND state=?5 AND agent_job_id IS ?6",
        )?
        .execute(params![
            key.run.as_str(),
            key.session.as_str(),
            key.turn.as_str(),
            state.as_str(),
            InterruptState::Reserved.as_str(),
            job
        ])?;
    if changed == 1 {
        emit(tx, lead)?;
    }
    Ok(changed == 1)
}

/// Records the plugin's report on the stop of its turn, when the stop is open for its
/// `generation`. Its stop ends the row `interrupted`, the turn's own end `rejected`. Answers
/// whether the report is a refusal of an open stop, for ReviewQ to send its own stop again.
pub(crate) fn record_stop_report(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    generation: &str,
    report: &StopReport,
) -> Result<bool, Error> {
    let job: Option<String> = tx
        .prepare_cached(
            "SELECT agent_job_id FROM interrupts WHERE run_id=?1
               AND lead_session_key=?2 AND agent_turn_id=?3 AND state=?4
               AND agent_job_id IS NOT NULL
               AND (presence_generation=?5 OR presence_generation IS NULL)",
        )?
        .query_row(
            params![
                lead.run_id().as_str(),
                lead.session_key().as_str(),
                report.turn.as_str(),
                InterruptState::Reserved.as_str(),
                generation
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(job) = job else {
        return Ok(false);
    };
    let state = match report.end {
        StoppedBy::Stop => InterruptState::Interrupted,
        StoppedBy::TurnEnd => InterruptState::Rejected,
        StoppedBy::Refusal => return Ok(true),
    };
    let key = StopKey {
        run: lead.run_id().clone(),
        session: lead.session_key().clone(),
        turn: report.turn.clone(),
    };
    finish(tx, lead, &key, Some(&job), state)?;
    Ok(false)
}

/// Ends `rejected` every open stop of `lead`'s session held by the presence `generation`, or
/// written before ReviewQ kept one, whose turn is not `turn`, which that presence now reports:
/// its process still reports, so it was not stopped.
pub(crate) fn end_other_turns(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    generation: &str,
    turn: &TurnId,
) -> Result<(), Error> {
    let changed = tx
        .prepare_cached(
            "UPDATE interrupts SET state=?5, check_at_ms=NULL WHERE run_id=?1
               AND lead_session_key=?2 AND agent_turn_id<>?3 AND state=?6
               AND agent_job_id IS NOT NULL
               AND (presence_generation=?4 OR presence_generation IS NULL)",
        )?
        .execute(params![
            lead.run_id().as_str(),
            lead.session_key().as_str(),
            turn.as_str(),
            generation,
            InterruptState::Rejected.as_str(),
            InterruptState::Reserved.as_str()
        ])?;
    if changed != 0 {
        emit(tx, lead)?;
    }
    Ok(())
}

/// Marks over, for one read of the agent's job list, every open stop of `session` in `run`
/// held by the presence `generation`, or written before ReviewQ kept one, that is not marked:
/// that presence ended or another took over. Answers the stops it marked, which the writer
/// hands to the settling task once its write commits.
pub(crate) fn mark_over(
    db: &Connection,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    now: i64,
) -> Result<Vec<StopKey>, Error> {
    let mut statement = db.prepare_cached(
        "UPDATE interrupts SET check_at_ms=?4 WHERE run_id=?1 AND lead_session_key=?2
           AND state=?5 AND agent_job_id IS NOT NULL AND check_at_ms IS NULL
           AND (presence_generation=?3 OR presence_generation IS NULL)
         RETURNING agent_turn_id",
    )?;
    let turns = statement
        .query_map(
            params![
                run.as_str(),
                session.as_str(),
                generation,
                now,
                InterruptState::Reserved.as_str()
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    stop_keys(run, session, turns)
}

/// Marks over, as `mark_over` does, every open stop of `session` in `run` held by a presence
/// other than `current`, which a report of `current` just recorded: another took over from it.
/// With `took_over`, this report took the session over, and those written before ReviewQ kept a
/// generation are marked too. A report that ran no statement for stops when it took over
/// leaves its stops to the next report, which finds them here.
pub(crate) fn mark_replaced(
    db: &Connection,
    run: &RunId,
    session: &SessionKey,
    current: &str,
    took_over: bool,
    now: i64,
) -> Result<Vec<StopKey>, Error> {
    let mut statement = db.prepare_cached(
        "UPDATE interrupts SET check_at_ms=?4 WHERE run_id=?1 AND lead_session_key=?2
           AND state=?5 AND agent_job_id IS NOT NULL AND check_at_ms IS NULL
           AND (presence_generation<>?3 OR presence_generation IS NULL AND ?6)
         RETURNING agent_turn_id",
    )?;
    let turns = statement
        .query_map(
            params![
                run.as_str(),
                session.as_str(),
                current,
                now,
                InterruptState::Reserved.as_str(),
                took_over
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    stop_keys(run, session, turns)
}

/// Ends every open stop of `session` in `run` held by the presence `generation`, whose process
/// is proved gone: `interrupted`, or `rejected` when the end of its turn was reported. Marks
/// over those written before ReviewQ kept a generation. Answers whether a stop ended, and the
/// stops it marked.
pub(crate) fn end_dead_generation(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    now: i64,
) -> Result<(bool, Vec<StopKey>), Error> {
    let changed = tx
        .prepare_cached(
            "UPDATE interrupts SET check_at_ms=NULL, state=CASE WHEN EXISTS(SELECT 1
                 FROM session_turns t WHERE t.session_key=interrupts.lead_session_key
                   AND t.turn_id=interrupts.agent_turn_id) THEN ?6 ELSE ?4 END
             WHERE run_id=?1 AND lead_session_key=?2 AND presence_generation=?3 AND state=?5
               AND agent_job_id IS NOT NULL",
        )?
        .execute(params![
            run.as_str(),
            session.as_str(),
            generation,
            InterruptState::Interrupted.as_str(),
            InterruptState::Reserved.as_str(),
            InterruptState::Rejected.as_str()
        ])?;
    let marked = mark_over(tx, run, session, generation, now)?;
    Ok((changed != 0, marked))
}

/// Ends the open stop of `turn` of `lead`'s session held by the presence `generation`, or
/// written before ReviewQ kept one, whose end that presence recorded. A turn that finished by
/// itself was not stopped: `rejected` now. A turn that ended in another way is marked over for
/// one read of the job list. Answers the stop it marked, which the writer hands to the settling
/// task once its write commits.
pub(crate) fn end_ended_turn(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    generation: &str,
    turn: &TurnId,
    normal: bool,
    now: i64,
) -> Result<Vec<StopKey>, Error> {
    let filter = "WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3 AND state=?4
        AND agent_job_id IS NOT NULL AND (presence_generation=?5 OR presence_generation IS NULL)";
    let (run, session) = (lead.run_id(), lead.session_key());
    if normal {
        let changed = tx
            .prepare_cached(&format!(
                "UPDATE interrupts SET state=?6, check_at_ms=NULL {filter}"
            ))?
            .execute(params![
                run.as_str(),
                session.as_str(),
                turn.as_str(),
                InterruptState::Reserved.as_str(),
                generation,
                InterruptState::Rejected.as_str()
            ])?;
        if changed != 0 {
            emit(tx, lead)?;
        }
        return Ok(Vec::new());
    }
    let marked = tx
        .prepare_cached(&format!(
            "UPDATE interrupts SET check_at_ms=?6 {filter} AND check_at_ms IS NULL"
        ))?
        .execute(params![
            run.as_str(),
            session.as_str(),
            turn.as_str(),
            InterruptState::Reserved.as_str(),
            generation,
            now
        ])?;
    Ok(if marked == 0 {
        Vec::new()
    } else {
        vec![StopKey {
            run: run.clone(),
            session: session.clone(),
            turn: turn.clone(),
        }]
    })
}

/// The open stop of `lead`'s session that the presence `generation` is named, held by it or
/// written before ReviewQ kept one, and whether the session has any open stop of an agent
/// launched as a job.
pub(crate) fn named_stop(
    db: &Connection,
    lead: &LeadTarget,
    generation: &str,
) -> Result<(Option<InterruptClaim>, bool), Error> {
    let mut statement = db.prepare_cached(
        "SELECT agent_turn_id, agent_job_id, presence_generation,
           presence_generation IS NULL OR presence_generation=?3
         FROM interrupts WHERE run_id=?1 AND lead_session_key=?2 AND state=?4
           AND agent_job_id IS NOT NULL",
    )?;
    let open = statement
        .query_map(
            params![
                lead.run_id().as_str(),
                lead.session_key().as_str(),
                generation,
                InterruptState::Reserved.as_str()
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let any = !open.is_empty();
    let named = match open.into_iter().find(|(_, _, _, ours)| *ours) {
        Some((turn, job, generation, _)) => Some(InterruptClaim {
            target: lead.clone(),
            job,
            turn: parse(&turn)?,
            state: InterruptState::Reserved,
            acquired: false,
            cursor: EventCursor::try_from(head(db)?).map_err(|_| Error::Internal)?,
            generation,
        }),
        None => None,
    };
    Ok((named, any))
}

/// Announces the end of a stop of `run` when the writer has no lead at hand.
pub(crate) fn announce_run(tx: &mut WriteTransaction<'_>, run: &RunId) -> Result<(), Error> {
    match crate::sessions::lead_for_run(tx, run)? {
        Some(lead) => emit(tx, &lead),
        None => {
            crate::events::record(tx, &[ResourceKey::Run(Some(run.clone()))])?;
            Ok(())
        }
    }
}

/// The keys of the stops of `session` in `run` whose turns are `turns`.
fn stop_keys(run: &RunId, session: &SessionKey, turns: Vec<String>) -> Result<Vec<StopKey>, Error> {
    turns
        .into_iter()
        .map(|turn| {
            Ok(StopKey {
                run: run.clone(),
                session: session.clone(),
                turn: parse(&turn)?,
            })
        })
        .collect()
}
