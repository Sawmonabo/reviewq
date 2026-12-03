//! What sessions reads of a presence for an agent, whose own statements name only its own
//! tables: one session's presence by its key, what a proof check needs, and the presences the
//! periodic end reads.

use reviewq_protocol::ids::{RunId, SessionKey, TurnId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::rows::parse;

/// A stored presence's generation, with the run and session it belongs to: what ends it.
#[derive(Clone, Debug)]
pub struct PresenceGeneration {
    pub run: RunId,
    pub session: SessionKey,
    pub generation: String,
}

/// One session's stored presence, as `stored_presence` reads it by the session's key.
pub struct StoredPresence {
    pub generation: String,
    pub turn_id: Option<String>,
    /// It reported within the last 30 seconds.
    pub live: bool,
    /// It is stored as ended, or went silent while the watch counts silence.
    pub gone: bool,
    /// The session is working.
    pub working: bool,
    /// The session is idle and holds no question.
    pub idle: bool,
    /// The request the running turn answers, when it was asked for: the latest prompt, while
    /// the session works on that prompt's turn and the prompt was typed or ReviewQ started it.
    pub request: Option<String>,
    /// How the turn the read named ended, when it did: its generation and whether normally.
    pub turn_end: Option<(String, bool)>,
}

/// What sessions holds of one session for a check of its agent's proof.
pub struct ProofFacts {
    /// `sessions` has a row for the key.
    pub known: bool,
    /// `None` without a presence row; else whether the presence is gone.
    pub gone: Option<bool>,
}

/// Every presence not stored as ended, as the periodic end reads it.
pub(crate) struct OpenPresences {
    /// Those gone by silence.
    pub(crate) silent: Vec<PresenceGeneration>,
    /// Every other, the unknown state of the first 35 seconds after a start included.
    pub(crate) not_gone: Vec<PresenceGeneration>,
}

/// The stored presence of `session`, and how `turn` ended when one is named; `None` before
/// the session's first report. With `typed`, whether the agent says the latest prompt was
/// typed, it also reads the request the running turn answers.
pub fn stored_presence(
    db: &Connection,
    session: &SessionKey,
    turn: Option<&TurnId>,
    typed: Option<bool>,
) -> Result<Option<StoredPresence>, Error> {
    Ok(db
        .prepare_cached(
            "SELECT p.generation, p.turn_id, reviewq_presence_live(p.seen_at_ms),
               reviewq_presence_gone(p.seen_at_ms), coalesce(s.state='working',0),
               coalesce(s.state='idle' AND s.questions_pending=0,0),
               CASE WHEN ?3 IS NOT NULL AND s.state='working' AND p.turn_id=p.latest_user_turn_id
                 AND (?3 OR EXISTS(SELECT 1 FROM messages m WHERE m.session_key=p.session_key
                   AND m.run_id=s.run_id AND m.agent_turn_id=p.latest_user_turn_id
                   AND m.agent_input_id=p.latest_user_item_id AND m.state='started'
                   AND m.actor_key IS NOT NULL AND m.purpose IN ('user','report_feedback')))
               THEN p.latest_user_item_id END,
               t.generation, t.normal
             FROM session_presence p JOIN sessions s USING(session_key)
             LEFT JOIN session_turns t ON t.session_key=p.session_key AND t.turn_id=?2
             WHERE p.session_key=?1",
        )?
        .query_row(
            params![session.as_str(), turn.map(TurnId::as_str), typed],
            |row| {
                let end: Option<String> = row.get(7)?;
                Ok(StoredPresence {
                    generation: row.get(0)?,
                    turn_id: row.get(1)?,
                    live: row.get(2)?,
                    gone: row.get(3)?,
                    working: row.get(4)?,
                    idle: row.get(5)?,
                    request: row.get(6)?,
                    turn_end: match end {
                        Some(generation) => Some((generation, row.get(8)?)),
                        None => None,
                    },
                })
            },
        )
        .optional()?)
}

/// Whether `sessions` knows `session`, and whether its presence is gone.
pub fn proof_facts(db: &Connection, session: &SessionKey) -> Result<ProofFacts, Error> {
    Ok(db
        .prepare_cached(
            "SELECT (SELECT reviewq_presence_gone(seen_at_ms) FROM session_presence
                 WHERE session_key=?1),
               EXISTS(SELECT 1 FROM sessions WHERE session_key=?1)",
        )?
        .query_row([session.as_str()], |row| {
            Ok(ProofFacts {
                gone: row.get(0)?,
                known: row.get(1)?,
            })
        })?)
}

/// Every presence not stored as ended, with its run, split by whether it is gone.
pub(crate) fn open_presences(db: &Connection) -> Result<OpenPresences, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.run_id, p.session_key, p.generation, reviewq_presence_gone(p.seen_at_ms)
         FROM session_presence p CROSS JOIN sessions s ON s.session_key=p.session_key
         WHERE p.seen_at_ms<>0",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
        ))
    })?;
    let mut open = OpenPresences {
        silent: Vec::new(),
        not_gone: Vec::new(),
    };
    for row in rows {
        let (run, session, generation, gone) = row?;
        let presence = PresenceGeneration {
            run: parse(&run)?,
            session: parse(&session)?,
            generation,
        };
        if gone {
            open.silent.push(presence);
        } else {
            open.not_gone.push(presence);
        }
    }
    Ok(open)
}
