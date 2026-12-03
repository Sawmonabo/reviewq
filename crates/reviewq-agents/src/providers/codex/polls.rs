//! What Codex's attention poll keeps of its own in `codex_session_polls`: where the next read of
//! a session's subagents starts, and the failed turn of the session a poll already reported.
//! The poll reads its row with the page of tracked sessions, and writes it in the same write
//! that records the poll's notifications.

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::{AgentStep, NativeChildCursor};
use reviewq_protocol::ids::{SessionKey, TurnId};
use rusqlite::{Connection, OptionalExtension, params};

/// The failed turn and the subagent cursor stored for `session`; neither when it has no row.
pub(super) fn last_poll(
    db: &Connection,
    session: &SessionKey,
) -> Result<(Option<TurnId>, Option<NativeChildCursor>), Error> {
    let row = db
        .prepare_cached(
            "SELECT failed_turn_id,subagent_cursor,subagents_archived FROM codex_session_polls
             WHERE session_key=?1",
        )?
        .query_row([session.as_str()], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<bool>>(2)?,
            ))
        })
        .optional()?;
    let Some((failure, cursor, archived)) = row else {
        return Ok((None, None));
    };
    let failure = failure
        .map(|turn| turn.parse().map_err(|_| Error::Internal))
        .transpose()?;
    let cursor = cursor.map(|cursor| NativeChildCursor {
        cursor,
        archived: archived.unwrap_or(false),
    });
    Ok((failure, cursor))
}

/// The step that stores what one poll of `session` found: `failed`, the failed turn it
/// reported, when it found one; and `subagents`, when it read the session's subagents, where
/// their next read starts (`None` inside once every page was read). It writes nothing the poll
/// did not find.
pub(super) fn record_poll(
    session: SessionKey,
    failed: Option<TurnId>,
    subagents: Option<Option<NativeChildCursor>>,
) -> AgentStep<()> {
    Box::new(move |db| {
        if let Some(turn) = failed {
            db.execute(
                "INSERT INTO codex_session_polls(session_key,failed_turn_id) VALUES(?1,?2)
                 ON CONFLICT(session_key) DO UPDATE SET failed_turn_id=excluded.failed_turn_id
                 WHERE failed_turn_id IS NOT excluded.failed_turn_id",
                params![session.as_str(), turn.as_str()],
            )?;
        }
        match subagents {
            Some(Some(next)) => {
                db.execute(
                    "INSERT INTO codex_session_polls(session_key,subagent_cursor,subagents_archived)
                     VALUES(?1,?2,?3)
                     ON CONFLICT(session_key) DO UPDATE SET subagent_cursor=excluded.subagent_cursor,
                       subagents_archived=excluded.subagents_archived
                     WHERE (subagent_cursor,subagents_archived)
                       IS DISTINCT FROM (excluded.subagent_cursor,excluded.subagents_archived)",
                    params![session.as_str(), next.cursor, next.archived],
                )?;
            }
            Some(None) => {
                db.execute(
                    "UPDATE codex_session_polls SET subagent_cursor=NULL,subagents_archived=NULL
                     WHERE session_key=?1 AND subagent_cursor IS NOT NULL",
                    [session.as_str()],
                )?;
            }
            None => {}
        }
        Ok(())
    })
}
