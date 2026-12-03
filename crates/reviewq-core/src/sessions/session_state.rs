//! What a session is doing, as its agent reports it, and the facts it shows about itself:
//! name, status, start time, model and effort.

use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::Error;
use crate::providers::agents::capabilities::{Delivery, Metadata};
use crate::providers::agents::registry::RegisteredAgent;
use crate::reports::passes::{lead_started, mark_started};

/// Bounded presentation facts observed from the agent's exact session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionMetadata {
    pub name: Option<String>,
    pub status: Option<String>,
    pub started_at_ms: Option<i64>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionActivity {
    pub phase: SessionState,
    pub has_questions: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionState {
    Idle,
    Working,
    Blocked,
    Failed,
}

/// What a lead's change of state means for its run's open pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PassEvent {
    /// The lead entered a turn: the pass records that its lead started, and a held pass
    /// reopens.
    LeadStarted,
    /// The lead failed: the pass records that its lead started, without reopening a hold.
    MarkStarted,
}

/// The facts a session row stores about its agent when it is made, so that no statement asks
/// which agent it belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SessionFacts {
    /// `direct` when ReviewQ sends messages itself, `polling` when the agent fetches them.
    pub(crate) delivery: &'static str,
    /// The agent reports its presence, so its sessions count as active only while it is there.
    pub(crate) reports_presence: bool,
    /// Messages wait while another session of the run works or holds an open question.
    pub(crate) run_activity_holds_messages: bool,
}

/// Whether ReviewQ sends messages to the session `key` itself, as its stored facts say.
pub(crate) fn sends_directly(db: &Connection, key: &str) -> Result<bool, Error> {
    Ok(db
        .prepare_cached("SELECT delivery='direct' FROM sessions WHERE session_key=?1")?
        .query_row([key], |row| row.get(0))?)
}

impl SessionFacts {
    /// The facts the session `key` keeps, which its subagents share.
    pub(crate) fn stored(db: &Connection, key: &str) -> Result<Self, Error> {
        let (delivery, reports_presence, run_activity_holds_messages): (String, bool, bool) = db
            .prepare_cached(
                "SELECT delivery,reports_presence,run_activity_holds_messages
                 FROM sessions WHERE session_key=?1",
            )?
            .query_row([key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        let delivery = [Delivery::Direct, Delivery::Polling]
            .into_iter()
            .map(delivery_label)
            .find(|label| *label == delivery)
            .ok_or(Error::Internal)?;
        Ok(Self {
            delivery,
            reports_presence,
            run_activity_holds_messages,
        })
    }

    /// The stored facts of `agent`'s sessions: how messages reach it, as the registry set it,
    /// and two of its declared capabilities.
    pub(crate) fn of(agent: &RegisteredAgent) -> Self {
        let capabilities = &agent.descriptor().capabilities;
        Self {
            delivery: delivery_label(agent.delivery),
            reports_presence: capabilities.reports_presence,
            run_activity_holds_messages: capabilities.run_activity_holds_messages,
        }
    }
}

/// How a session's row stores the way messages reach it.
fn delivery_label(delivery: Delivery) -> &'static str {
    match delivery {
        Delivery::Direct => "direct",
        Delivery::Polling => "polling",
    }
}

/// Stores a session's observed state and returns whether it changed. When the session is its
/// run's lead, `pass_event` says what the change means for the run's open pass, and reports
/// records it in the same transaction.
pub(crate) fn record_session_state(
    db: &Connection,
    session: &str,
    state: Option<&str>,
    questions: bool,
) -> Result<bool, Error> {
    let before = db
        .prepare_cached(
            "SELECT s.run_id, s.state, r.lead_session_key IS s.session_key
             FROM sessions s LEFT JOIN runs r ON r.run_id=s.run_id
             WHERE s.session_key=?1 AND (s.state,s.questions_pending) IS DISTINCT FROM (?2,?3)",
        )?
        .query_row(params![session, state, questions], |row| {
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
    db.prepare_cached("UPDATE sessions SET state=?2,questions_pending=?3 WHERE session_key=?1")?
        .execute(params![session, state, questions])?;
    if lead && let Some(event) = pass_event(previous.as_deref(), state) {
        let time = unix_millis().ok_or(Error::Internal)?;
        match event {
            PassEvent::LeadStarted => lead_started(db, &run, time)?,
            PassEvent::MarkStarted => mark_started(db, &run, time)?,
        }
    }
    Ok(true)
}

/// What a lead moving from `previous` to `next` means for its pass. Entering working or
/// blocked from anything else starts a turn; moving between them is the same turn going on.
/// Becoming failed has started the pass too, without reopening a hold.
pub(crate) fn pass_event(previous: Option<&str>, next: Option<&str>) -> Option<PassEvent> {
    let in_turn = |state: Option<&str>| matches!(state, Some("working" | "blocked"));
    if in_turn(next) && !in_turn(previous) {
        Some(PassEvent::LeadStarted)
    } else if next == Some("failed") {
        Some(PassEvent::MarkStarted)
    } else {
        None
    }
}

/// The stored state and questions flag of an observed activity, or none.
pub(crate) fn activity_columns(activity: Option<SessionActivity>) -> (Option<&'static str>, bool) {
    let Some(value) = activity else {
        return (None, false);
    };
    let phase = match value.phase {
        SessionState::Idle => "idle",
        SessionState::Working => "working",
        SessionState::Blocked => "blocked",
        SessionState::Failed => "failed",
    };
    (Some(phase), value.has_questions)
}

pub(crate) fn read_metadata(db: &Connection, session: &str) -> Result<SessionMetadata, Error> {
    Ok(db.query_row(
        "SELECT s.agent_name, coalesce(s.agent_status, s.state), s.agent_started_at_ms,
                coalesce(s.agent_model, c.model), coalesce(s.agent_effort, c.effort)
         FROM sessions s LEFT JOIN session_presence c USING(session_key)
         WHERE s.session_key=?1",
        [session],
        |row| metadata_from_row(row, 0),
    )?)
}

pub(crate) fn metadata_from_row(row: &Row<'_>, index: usize) -> rusqlite::Result<SessionMetadata> {
    Ok(SessionMetadata {
        name: row.get(index)?,
        status: row.get(index + 1)?,
        started_at_ms: row.get(index + 2)?,
        model: row.get(index + 3)?,
        effort: row.get(index + 4)?,
    })
}

/// Stores the observed metadata facts. A full update replaces name, status and start time, clearing
/// any the session no longer reports; an update that carries no fact at all came without
/// thread data and keeps every stored one. Model and effort keep their stored values.
pub(crate) fn record_metadata(
    db: &Connection,
    session: &str,
    value: &SessionMetadata,
    update: Metadata,
) -> Result<bool, Error> {
    let observed = (
        value.name.as_deref(),
        value.status.as_deref(),
        value.started_at_ms,
        value.model.as_deref(),
        value.effort.as_deref(),
    );
    let changed = db.execute(
        "WITH observed AS (
            SELECT CASE WHEN ?7 THEN ?2 ELSE coalesce(?2,agent_name) END AS name,
                CASE WHEN ?7 THEN ?3 ELSE coalesce(?3,agent_status) END AS status,
                CASE WHEN ?7 THEN ?4 ELSE coalesce(?4,agent_started_at_ms) END AS started_at_ms,
                coalesce(?5,agent_model) AS model,
                CASE WHEN ?5 IS NOT NULL AND ?5 IS NOT agent_model THEN ?6
                    ELSE coalesce(?6,agent_effort) END AS effort
            FROM sessions WHERE session_key=?1
         ) UPDATE sessions
            SET agent_name=observed.name, agent_status=observed.status,
                agent_started_at_ms=observed.started_at_ms, agent_model=observed.model,
                agent_effort=observed.effort,
                agent_loaded=CASE WHEN observed.status='not_loaded' THEN 0 END
         FROM observed WHERE session_key=?1 AND
            (agent_name,agent_status,agent_started_at_ms,agent_model,agent_effort)
              IS DISTINCT FROM (observed.name,observed.status,observed.started_at_ms,observed.model,observed.effort)",
        params![
            session,
            observed.0,
            observed.1,
            observed.2,
            observed.3,
            observed.4,
            matches!(update, Metadata::Full) && *value != SessionMetadata::default()
        ],
    )?;
    Ok(changed != 0)
}
