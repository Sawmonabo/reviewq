//! Exact lead registration, scoped admissions, and fenced delivery outcomes.

use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::sessions::{HostActivity, HostPhase};

pub(crate) mod children;
pub(crate) mod claude;
pub(crate) mod recovery;

/// Stores a session's observed activity and returns whether it changed. When the session is
/// its run's lead and becomes working or blocked from anything else, it started a turn: the
/// run's open pass records that its lead started and a held pass reopens. Moving between
/// working and blocked is the same turn continuing. A lead that becomes failed has started the
/// pass too, without reopening a hold.
pub(crate) fn record_activity(
    db: &Connection,
    session: &str,
    phase: Option<&str>,
    questions: bool,
) -> Result<bool, Error> {
    let before = db
        .prepare_cached(
            "SELECT s.run_id, s.host_activity, r.lead_session_key IS s.session_key
             FROM sessions s LEFT JOIN runs r ON r.run_id=s.run_id
             WHERE s.session_key=?1 AND (s.host_activity,s.host_questions) IS DISTINCT FROM (?2,?3)",
        )?
        .query_row(params![session, phase, questions], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .optional()?;
    let Some((run, previous, lead)) = before else {
        return Ok(false);
    };
    db.prepare_cached(
        "UPDATE sessions SET host_activity=?2,host_questions=?3 WHERE session_key=?1",
    )?
    .execute(params![session, phase, questions])?;
    if lead {
        let in_turn = |phase: Option<&str>| matches!(phase, Some("working" | "blocked"));
        if in_turn(phase) && !in_turn(previous.as_deref()) {
            crate::sqlite::report_drafts::passes::lead_started(
                db,
                &run,
                unix_millis().ok_or(Error::Internal)?,
            )?;
        } else if phase == Some("failed") {
            crate::sqlite::report_drafts::passes::mark_started(
                db,
                &run,
                unix_millis().ok_or(Error::Internal)?,
            )?;
        }
    }
    Ok(true)
}

pub(crate) fn activity_columns(activity: Option<HostActivity>) -> (Option<&'static str>, bool) {
    let Some(value) = activity else {
        return (None, false);
    };
    let phase = match value.phase {
        HostPhase::Idle => "idle",
        HostPhase::Working => "working",
        HostPhase::Blocked => "blocked",
        HostPhase::Failed => "failed",
    };
    (Some(phase), value.has_questions)
}
