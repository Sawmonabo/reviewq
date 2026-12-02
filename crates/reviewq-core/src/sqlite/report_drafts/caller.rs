//! Attributes a reviewing tool call or a hook to a run's lead or to a verified child of it, inside the
//! transaction of the read or write it guards.

use reviewq_protocol::ids::{AgentSessionId, RunId, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::hosts::identity::{HostProvider, LeadTarget};
use crate::queue;
use crate::reports::{CallBinding, Caller, CallingAgent, HookSession, HostSession};
use crate::rows::parse;

/// The lead or verified child that made `binding`'s call. `Forbidden` when the call cannot be
/// attributed to a run's lead or a verified child of it.
pub(crate) fn resolve(db: &Connection, binding: &CallBinding) -> Result<Caller, Error> {
    let (lead, agent) = attribute(db, &binding.session)?;
    Ok(Caller {
        lead,
        agent,
        call_id: binding.call_id.clone(),
        turn: binding.turn.clone(),
    })
}

pub(crate) fn attribute(
    db: &Connection,
    session: &HostSession,
) -> Result<(LeadTarget, CallingAgent), Error> {
    match session {
        HostSession::Claude { session, agent } => {
            let lead = known(run_lead(db, session))?.ok_or(Error::Forbidden)?;
            if lead.binding().identity().provider() != HostProvider::Claude {
                return Err(Error::Forbidden);
            }
            let agent = agent
                .clone()
                .map_or(CallingAgent::Lead, CallingAgent::ClaudeSubagent);
            Ok((lead, agent))
        }
        HostSession::Codex { thread, parent } => codex(db, thread, parent.as_ref()),
    }
}

fn codex(
    db: &Connection,
    thread: &AgentSessionId,
    parent: Option<&AgentSessionId>,
) -> Result<(LeadTarget, CallingAgent), Error> {
    if let Some(lead) = thread_lead(db, thread.as_str())? {
        return Ok((lead, CallingAgent::Lead));
    }
    let mut lead = None;
    if let Some(parent) = parent {
        lead = thread_lead(db, parent.as_str())?;
        if lead.is_none() {
            lead = bound_child_lead(db, parent)?;
        }
    }
    if lead.is_none() {
        lead = discovered_lead(db, thread)?;
    }
    let lead = lead.ok_or(Error::Forbidden)?;
    Ok((lead, CallingAgent::CodexThread(thread.clone())))
}

/// The lead whose registered Codex thread is `thread`, on a review of a configured project. A
/// thread registered under two profiles cannot be told apart and is refused.
fn thread_lead(db: &Connection, thread: &str) -> Result<Option<LeadTarget>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.session_key FROM sessions s
         JOIN runs u ON u.run_id=s.run_id AND u.lead_session_key=s.session_key
         JOIN reviews r ON r.review_id=u.review_id
         JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE s.provider='codex' AND s.native_id=?1
         LIMIT 2",
    )?;
    let keys: Vec<String> = statement
        .query_map([thread], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    match keys.as_slice() {
        [] => Ok(None),
        [key] => known(run_lead(db, &parse(key)?)),
        _ => Err(Error::Forbidden),
    }
}

/// The lead of the run `parent` is already bound to as a child: a discovered child session
/// of the run, or a thread whose earlier tool call the run accepted.
fn bound_child_lead(db: &Connection, parent: &AgentSessionId) -> Result<Option<LeadTarget>, Error> {
    let runs = runs_of(
        db,
        "SELECT run_id FROM sessions WHERE native_id=?1 AND provider='codex'
           AND parent_session_key IS NOT NULL
         UNION SELECT run_id FROM report_tool_calls WHERE provider='codex' AND agent_session_id=?1
         LIMIT 2",
        parent,
    )?;
    run_codex_lead(db, runs)
}

/// The lead of the run whose discovered children include `thread`.
fn discovered_lead(db: &Connection, thread: &AgentSessionId) -> Result<Option<LeadTarget>, Error> {
    let runs = runs_of(
        db,
        "SELECT run_id FROM sessions WHERE native_id=?1 AND provider='codex'
           AND parent_session_key IS NOT NULL LIMIT 2",
        thread,
    )?;
    run_codex_lead(db, runs)
}

fn runs_of(db: &Connection, sql: &str, thread: &AgentSessionId) -> Result<Vec<String>, Error> {
    let mut statement = db.prepare_cached(sql)?;
    let rows = statement.query_map([thread.as_str()], |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The one run's lead, when its own Codex thread binds to it as `thread_lead` binds a lead.
fn run_codex_lead(db: &Connection, runs: Vec<String>) -> Result<Option<LeadTarget>, Error> {
    let [run] = runs.as_slice() else {
        return Ok(None);
    };
    let Some(lead) = queue::lead_for_run(db, &parse(run)?)? else {
        return Ok(None);
    };
    let bound = thread_lead(db, lead.binding().identity().native_id().as_str())?;
    Ok(bound.filter(|bound| bound == &lead))
}

/// The session a hook names, its run, and whether it is that run's registered lead. `None`
/// for a session in no run, or a Codex thread that two profiles share.
pub(crate) fn hook(
    db: &Connection,
    session: &HookSession,
) -> Result<Option<(RunId, SessionKey, bool)>, Error> {
    let (sql, key) = match session {
        HookSession::Claude(key) => (
            "SELECT s.run_id, s.session_key, r.lead_session_key=s.session_key
             FROM sessions s JOIN runs r USING(run_id) WHERE s.session_key=?1",
            key.as_str(),
        ),
        HookSession::Codex(thread) => (
            "SELECT s.run_id, s.session_key, r.lead_session_key=s.session_key
             FROM sessions s JOIN runs r USING(run_id)
             WHERE s.native_id=?1 AND s.provider='codex' LIMIT 2",
            thread.as_str(),
        ),
    };
    let mut statement = db.prepare_cached(sql)?;
    let rows: Vec<(String, String, bool)> = statement
        .query_map(params![key], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    match rows.as_slice() {
        [(run, session, lead)] => Ok(Some((parse(run)?, parse(session)?, *lead))),
        _ => Ok(None),
    }
}

/// `Ok(None)` for `NotFound`, any other error unchanged.
fn known(result: Result<LeadTarget, Error>) -> Result<Option<LeadTarget>, Error> {
    match result {
        Ok(lead) => Ok(Some(lead)),
        Err(Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The lead of the run whose registered lead session is `session`, or `NotFound`.
pub(crate) fn run_lead(db: &Connection, session: &SessionKey) -> Result<LeadTarget, Error> {
    let run = db
        .query_row(
            "SELECT r.run_id FROM sessions s
             JOIN runs r ON r.run_id=s.run_id AND r.lead_session_key=s.session_key
             WHERE s.session_key=?1",
            [session.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let lead = queue::lead_for_run(db, &parse(&run)?)?.ok_or(Error::NotFound)?;
    if lead.session_key() != session {
        return Err(Error::NotFound);
    }
    Ok(lead)
}
