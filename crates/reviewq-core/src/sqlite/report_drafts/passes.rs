//! What stays of the pass statements until the stop check and the read-back move: the stop
//! gate, the read-back and the Codex stop hook's report.

use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::ids::RunId;
use reviewq_protocol::tools::reviewing::results::FindingLine;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};

use crate::Error;
use crate::reports::passes::{current, describe, lead_seen, open_pass};
use crate::reports::record_rows::{self, LINE_COLUMNS};
use crate::reports::records::active_findings;
use crate::reports::rules::{GateDecision, GateFacts, gate};
use crate::reports::{GateAnswer, GateRequest, ReadBack};
use crate::sessions::HookSession;

const RELEASE: GateAnswer = GateAnswer {
    decision: GateDecision::Release { blocks: 0 },
    pass: None,
    active_findings: 0,
};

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
    Ok(
        match crate::sessions::session_in_run(db, &request.session)? {
            Some((_, _, true)) => None,
            _ => Some(RELEASE),
        },
    )
}

/// Answers one stop request and, for Codex, stores that its stop hook reported.
pub(crate) fn answer(db: &Connection, request: &GateRequest) -> Result<GateAnswer, Error> {
    if matches!(request.session, HookSession::Codex(_)) {
        db.prepare_cached(
            "INSERT INTO codex_stop_hook_reported(singleton) VALUES(1) ON CONFLICT DO NOTHING",
        )?
        .execute([])?;
    }
    let Some((run, session, true)) = crate::sessions::session_in_run(db, &request.session)? else {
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
            "SELECT s.questions_pending=1 OR s.state IS 'blocked' OR s.permission_pending=1
               OR EXISTS(SELECT 1 FROM agent_questions q WHERE q.session_key=s.session_key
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
    let Some((run, _, true)) = crate::sessions::session_in_run(db, session)? else {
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
