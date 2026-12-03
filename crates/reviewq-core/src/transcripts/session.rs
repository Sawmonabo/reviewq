//! Which agent session a transcript belongs to, read with the actor's access checked.

use std::collections::BTreeMap;

use reviewq_protocol::ids::{AgentSessionId, InputId, RunId, SessionKey, TurnId};
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, params};

use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::providers::agents::identity::{AgentBinding, AgentIdentity, SessionTarget};
use crate::queue;
use crate::rows::{parse, parsed, path, text};
use crate::sessions::identity::HostProvider;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptSession {
    pub target: SessionTarget,
    pub binding: AgentBinding,
    pub source: Option<AbsolutePath>,
    pub parent: Option<TranscriptParent>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptParent {
    pub session_key: SessionKey,
    pub session_id: AgentSessionId,
    pub root_session_id: Option<AgentSessionId>,
    pub source: Option<AbsolutePath>,
}

/// The session `session` of `run` as `actor` may read it, inside the caller's transaction.
pub(crate) fn load(
    connection: &Connection,
    actor: &Actor,
    run: RunId,
    session: SessionKey,
) -> Result<TranscriptSession, Error> {
    let access = crate::sessions::scope(connection, actor)?;
    let mut query = connection.prepare_cached(
        "SELECT r.review_id,s.provider,s.agent_home,s.agent_id,s.cwd,s.source_path,
                p.session_key,p.agent_id,p.source_path,
                (SELECT root.agent_id FROM sessions root WHERE root.session_key=r.lead_session_key AND root.run_id=r.run_id)
         FROM sessions s JOIN runs r ON r.run_id=s.run_id
         LEFT JOIN sessions p ON p.session_key=s.parent_session_key AND p.run_id=r.run_id
         WHERE s.run_id=?1 AND s.session_key=?2 AND
         (s.parent_session_key IS NULL OR p.provider=s.provider AND p.agent_home=s.agent_home)",
    )?;
    let mut rows = query.query(params![run.as_str(), session.as_str()])?;
    let row = rows.next()?.ok_or(Error::NotFound)?;
    let review = parse(text(row, 0)?)?;
    let source = queue::identity(connection, &review)?;
    queue::allow_review(connection, access, &review, &source)?;
    let identity = AgentIdentity::new(parsed(row, 1)?, path(row.get(2)?)?, parse(text(row, 3)?)?);
    if matches!(actor.scope(), ActorScope::AgentSession(owner) if *owner != identity) {
        return Err(Error::NotFound);
    }
    let parent = match row.get::<_, Option<String>>(6)? {
        None => None,
        Some(key) => Some(TranscriptParent {
            session_key: parse(&key)?,
            session_id: parse(text(row, 7)?)?,
            root_session_id: if identity.provider() == HostProvider::Claude {
                row.get::<_, Option<String>>(9)?
                    .as_deref()
                    .map(parse)
                    .transpose()?
            } else {
                None
            },
            source: row.get::<_, Option<Vec<u8>>>(8)?.map(path).transpose()?,
        }),
    };
    Ok(TranscriptSession {
        target: SessionTarget::new(review, run, session),
        binding: AgentBinding::new(identity, path(row.get(4)?)?),
        source: row.get::<_, Option<Vec<u8>>>(5)?.map(path).transpose()?,
        parent,
    })
}

/// The turn of each of `items` that the service delivered itself and saw start, after checking
/// that `source` is still the session's transcript.
pub(crate) fn user_turns(
    db: &Connection,
    actor: &Actor,
    source: &TranscriptSession,
    items: &[InputId],
) -> Result<BTreeMap<InputId, TurnId>, Error> {
    let run = source.target.run_id().clone();
    let session = source.target.session_key().clone();
    if load(db, actor, run.clone(), session.clone())? != *source {
        return Err(Error::CursorExpired);
    }
    let ids = serde_json::to_string(&items.iter().map(|value| value.as_str()).collect::<Vec<_>>())
        .map_err(|_| Error::Internal)?;
    let mut result = BTreeMap::new();
    let mut select = db.prepare_cached(
        "SELECT m.agent_input_id,m.agent_turn_id FROM json_each(?3) j JOIN messages m ON m.agent_input_id=j.value
         WHERE m.run_id=?1 AND m.session_key=?2 AND m.state='started' AND m.actor_key IS NOT NULL",
    )?;
    let mut rows = select.query(params![run.as_str(), session.as_str(), ids])?;
    while let Some(row) = rows.next()? {
        let entry = parse(text(row, 0)?)?;
        let turn = parse(text(row, 1)?)?;
        if result.insert(entry, turn).is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok(result)
}
