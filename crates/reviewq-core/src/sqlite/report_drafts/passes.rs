//! What stays of the pass statements until the stop check, the read-back and sessions' activity
//! writer move: the stop gate, the read-back, the Codex stop hook's report, and the two writes
//! the stored activity of a run's lead makes on its pass.

use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::ids::RunId;
use reviewq_protocol::tools::reviewing::results::FindingLine;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};

use super::caller;
use crate::Error;
use crate::reports::passes::{current, describe, lead_seen, open_pass, resume_pass};
use crate::reports::record_rows::{self, LINE_COLUMNS};
use crate::reports::records::active_findings;
use crate::reports::rules::{GateDecision, GateFacts, gate};
use crate::reports::{GateAnswer, GateRequest, HookSession, ReadBack};

const RELEASE: GateAnswer = GateAnswer {
    decision: GateDecision::Release { blocks: 0 },
    pass: None,
    active_findings: 0,
};

/// The run's lead started a turn, as its stored activity shows: the open pass records that
/// its lead started, and a held pass reopens. Inside the transaction that stores the lead's
/// activity. A hold records its lead as working first, so the activity that follows the
/// holding turn is a change only once the lead was seen out of that turn.
pub(crate) fn lead_started(db: &Connection, run: &str, time: i64) -> Result<(), Error> {
    mark_started(db, run, time)?;
    resume_pass(db, run, None, true)
}

/// The open pass records that its lead started, once: the lead started a turn, called, or
/// failed. Settling waits for it.
pub(crate) fn mark_started(db: &Connection, run: &str, time: i64) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE review_passes SET lead_started_at_ms=?2
         WHERE run_id=?1 AND state<>'closed' AND lead_started_at_ms IS NULL",
    )?
    .execute(params![run, time])?;
    Ok(())
}

/// The release of a stop request that needs no write: one from a session that is not a run's
/// lead, when it is Claude's or Codex's stop hook report is already stored. `None` when the
/// request needs `answer`.
pub(crate) fn released(
    db: &Connection,
    request: &GateRequest,
) -> Result<Option<GateAnswer>, Error> {
    if matches!(request.session, HookSession::Codex(_)) && !stop_hook_reported(db)? {
        return Ok(None);
    }
    Ok(match caller::hook(db, &request.session)? {
        Some((_, _, true)) => None,
        _ => Some(RELEASE),
    })
}

/// Answers one stop request and, for Codex, stores that its stop hook reported.
pub(crate) fn answer(db: &Connection, request: &GateRequest) -> Result<GateAnswer, Error> {
    if matches!(request.session, HookSession::Codex(_)) {
        db.prepare_cached(
            "INSERT INTO codex_stop_hook_reported(singleton) VALUES(1) ON CONFLICT DO NOTHING",
        )?
        .execute([])?;
    }
    let Some((run, session, true)) = caller::hook(db, &request.session)? else {
        return Ok(RELEASE);
    };
    let time = unix_millis().ok_or(Error::Internal)?;
    let run = run.as_str();
    lead_seen(db, run, request.turn.as_ref(), time)?;
    let row = current(db, run)?;
    let turn = request.turn.as_ref().map(|turn| turn.as_str());
    let blocks = row
        .as_ref()
        .filter(|row| row.gate_turn.as_deref() == turn)
        .map_or(0, |row| row.stop_blocks);
    let pending_question: bool = db
        .prepare_cached(
            "SELECT s.host_questions=1 OR s.host_activity IS 'blocked'
               OR EXISTS(SELECT 1 FROM claude_companions c WHERE c.session_key=s.session_key
                    AND (c.permission_turn_id IS NOT NULL OR c.permission_unbound=1))
               OR EXISTS(SELECT 1 FROM native_async_questions q WHERE q.session_key=s.session_key
                    AND q.state IN ('pending','submitting','uncertain'))
             FROM sessions s WHERE s.session_key=?1",
        )?
        .query_row([session.as_str()], |row| row.get(0))?;
    let decision = gate(GateFacts {
        role: CallerRole::Lead,
        pass: row.as_ref().map(|row| row.state),
        pending_question,
        stop_hook_active: request.stop_hook_active,
        blocks,
    });
    let pass = match &row {
        Some(row) => {
            let (GateDecision::Release { blocks } | GateDecision::Block { blocks }) = decision;
            db.prepare_cached(
                "UPDATE review_passes SET stop_turn_id=?2, stop_blocks=?3 WHERE pass_id=?1",
            )?
            .execute(params![row.id.get(), turn, blocks])?;
            Some(describe(db, row)?)
        }
        None => None,
    };
    Ok(GateAnswer {
        decision,
        pass,
        active_findings: active_findings(db, run)?,
    })
}

/// The open pass and every active finding, newest change first, for a run's lead session.
pub(crate) fn read_back(db: &Connection, session: &HookSession) -> Result<Option<ReadBack>, Error> {
    let Some((run, _, true)) = caller::hook(db, session)? else {
        return Ok(None);
    };
    Ok(Some(ReadBack {
        pass: open_pass(db, run.as_str())?,
        findings: lines(db, &run, "f.sequence DESC")?,
    }))
}

/// One line per active finding of `run`, in `order` over `report_draft_findings f`.
pub(crate) fn lines(db: &Connection, run: &RunId, order: &str) -> Result<Vec<FindingLine>, Error> {
    let sql = format!(
        "SELECT {LINE_COLUMNS} FROM report_draft_findings f
         JOIN report_draft_changes c ON c.run_id=f.run_id AND c.sequence=f.sequence
         WHERE f.run_id=?1 AND f.state='active' ORDER BY {order}"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut found = statement.query([run.as_str()])?;
    let mut lines = Vec::new();
    while let Some(row) = found.next()? {
        lines.push(record_rows::line(row)?);
    }
    Ok(lines)
}

/// Whether Codex's stop hook has ever reported on this installation.
pub(crate) fn stop_hook_reported(db: &Connection) -> Result<bool, Error> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM codex_stop_hook_reported)")?
        .query_row([], |row| row.get(0))?)
}
