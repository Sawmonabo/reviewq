//! The stop check: an agent's stop hook asks, at the end of every turn, whether the turn may
//! end. A run's lead that still owes its closing call is kept in its turn with the block text;
//! every other conversation is let go.
//!
//! A conversation that leads no run is let go by a read alone. Only a lead's request writes: it
//! records that the lead was seen and stores the block count for the turn on the pass.

use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::ids::TurnId;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::calls::StopCheckReply;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};

use super::Reports;
use super::passes::{OpenPass, current, describe, findings_saved, lead_seen, owed};
use super::records::active_findings;
use super::rules::{self, GateDecision, GateFacts};
use crate::Error;
use crate::sessions::HookSession;
use crate::sqlite::report_drafts::passes::{codex_report_pending, record_codex_report};

/// The answer for a conversation that leads no run.
const RELEASE: Checked = Checked {
    decision: GateDecision::Release { blocks: 0 },
    pass: None,
    active_findings: 0,
};

/// What the check decided and what the block text names.
struct Checked {
    decision: GateDecision,
    pass: Option<OpenPass>,
    active_findings: u32,
}

/// Answers the stop hook of `session`'s agent: a block with the text the agent shows the model,
/// or a release. `turn` is the turn that is ending, when the hook names it, and
/// `stop_hook_active` says this stop follows a block. A conversation that leads no run is
/// released.
pub async fn stop_check(
    reports: &Reports<'_>,
    session: HookSession,
    turn: Option<TurnId>,
    stop_hook_active: bool,
) -> Result<StopCheckReply, Error> {
    let checked = check(reports, session, turn, stop_hook_active).await?;
    Ok(block_text(&checked).map_or_else(StopCheckReply::allow, StopCheckReply::block))
}

/// Applies `rules::gate` to the stored facts and stores the decision's block count for the
/// turn on the pass. A run's lead is checked in one write; any other conversation, including
/// one in no run, is released by the read before it. A Codex request also stores that Codex's
/// stop hook has reported, once; the hook runs for every Codex conversation, so a released
/// request writes nothing once that is stored.
async fn check(
    reports: &Reports<'_>,
    session: HookSession,
    turn: Option<TurnId>,
    stop_hook_active: bool,
) -> Result<Checked, Error> {
    let store = reports.core.store();
    let probe = session.clone();
    let released = store.read(move |db| released(db, &probe)).await?;
    if let Some(checked) = released {
        return Ok(checked);
    }
    store
        .write(move |tx| answer(tx, &session, turn.as_ref(), stop_hook_active))
        .await
}

/// The release of a stop request that needs no write: one from a conversation that is not a
/// run's lead, once a Codex request has nothing to store. `None` when the request needs
/// `answer`.
fn released(db: &Connection, session: &HookSession) -> Result<Option<Checked>, Error> {
    if codex_report_pending(db, session)? {
        return Ok(None);
    }
    Ok(match crate::sessions::session_in_run(db, session)? {
        Some((_, _, true)) => None,
        _ => Some(RELEASE),
    })
}

/// Answers one stop request inside the write.
fn answer(
    db: &Connection,
    session: &HookSession,
    turn: Option<&TurnId>,
    stop_hook_active: bool,
) -> Result<Checked, Error> {
    record_codex_report(db, session)?;
    let Some((run, session, true)) = crate::sessions::session_in_run(db, session)? else {
        return Ok(RELEASE);
    };
    let time = unix_millis().ok_or(Error::Internal)?;
    let run = run.as_str();
    lead_seen(db, run, turn, time)?;
    let row = current(db, run)?;
    let turn = turn.map(|turn| turn.as_str());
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
    let decision = rules::gate(GateFacts {
        role: CallerRole::Lead,
        pass: row.as_ref().map(|row| row.state),
        pending_question,
        stop_hook_active,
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
    Ok(Checked {
        decision,
        pass,
        active_findings: active_findings(db, run)?,
    })
}

/// The block text, in under 600 characters plus a question the lead asked before the pass
/// reopened: how many findings are saved, what each of the two calls does, and that one of
/// them is owed before the turn ends. `None` for a release.
fn block_text(checked: &Checked) -> Option<String> {
    let GateDecision::Block { .. } = checked.decision else {
        return None;
    };
    let owed = checked.pass.as_ref().map_or_else(
        || {
            format!(
                "Call {}, which shows the user what is saved, or {} if the review must wait for the user's reply.",
                Tool::SubmitReview.as_str(),
                Tool::WaitForUser.as_str()
            )
        },
        owed,
    );
    Some(format!(
        "This review is not submitted yet, and {}. {owed} Make one of these calls before you stop.",
        findings_saved(checked.active_findings)
    ))
}
