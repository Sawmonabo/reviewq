//! The session reads that tie a reviewing tool call or a hook to a run's lead, inside the
//! transaction of the read or write it guards.

use reviewq_protocol::ids::{AgentSessionId, RunId, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::queue;
use crate::reports::HookSession;
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};

/// The lead whose registered session of `provider` is `agent_id`, on a review of a configured
/// project. A session registered under two agent homes cannot be told apart and is
/// `Forbidden`.
pub fn lead_of_registered_session(
    db: &Connection,
    provider: HostProvider,
    agent_id: &AgentSessionId,
) -> Result<Option<LeadTarget>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.session_key FROM sessions s
         JOIN runs u ON u.run_id=s.run_id AND u.lead_session_key=s.session_key
         JOIN reviews r ON r.review_id=u.review_id
         JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE s.provider=?1 AND s.native_id=?2
         LIMIT 2",
    )?;
    let keys: Vec<String> = statement
        .query_map(params![provider.as_str(), agent_id.as_str()], |row| {
            row.get(0)
        })?
        .collect::<Result<_, _>>()?;
    match keys.as_slice() {
        [] => Ok(None),
        [key] => match run_lead(db, &parse(key)?) {
            Ok(lead) => Ok(Some(lead)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        },
        _ => Err(Error::Forbidden),
    }
}

/// The runs that recorded `agent_id`, a session of `provider`, as a subagent: at most two.
pub fn runs_with_subagent(
    db: &Connection,
    provider: HostProvider,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    subagent_runs(
        db,
        "SELECT DISTINCT run_id FROM sessions WHERE native_id=?1 AND provider=?2
           AND parent_session_key IS NOT NULL LIMIT 2",
        provider,
        agent_id,
    )
}

/// The run of each recording of `agent_id`, a session of `provider`, as a subagent: at most two.
/// A session one run recorded twice, under two profiles, gives that run twice.
pub fn subagent_recordings(
    db: &Connection,
    provider: HostProvider,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    subagent_runs(
        db,
        "SELECT run_id FROM sessions WHERE native_id=?1 AND provider=?2
           AND parent_session_key IS NOT NULL LIMIT 2",
        provider,
        agent_id,
    )
}

fn subagent_runs(
    db: &Connection,
    sql: &str,
    provider: HostProvider,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    let mut statement = db.prepare_cached(sql)?;
    let rows = statement.query_map(params![agent_id.as_str(), provider.as_str()], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|run| parse(&run?)).collect()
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

/// The lead of the run whose registered lead session is `session`, or `NotFound`.
pub fn run_lead(db: &Connection, session: &SessionKey) -> Result<LeadTarget, Error> {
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
