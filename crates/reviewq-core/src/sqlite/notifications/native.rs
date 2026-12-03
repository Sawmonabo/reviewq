//! What the attention poll reads and writes of Codex's own until each moves to its owner: the
//! page of tracked Codex sessions, and the failed turn a poll already reported.

use reviewq_protocol::ids::{SessionKey, TurnId};
use rusqlite::{Connection, params};

use crate::Error;
use crate::actor::Actor;
use crate::providers::agents::provider::{NativeChildCursor, TrackedSession};
use crate::rows::parse;
use crate::transcripts::session;

/// One page of tracked Codex sessions: the ones after `after` in key order, continuing from
/// the first once the end is reached, so a poll observes a page whenever any session is
/// tracked and no session twice in one page.
pub(crate) fn tracked(
    db: &Connection,
    after: Option<SessionKey>,
) -> Result<Vec<TrackedSession>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.run_id,s.session_key,f.native_turn_id,s.child_scan_cursor,s.child_scan_archived,x.started_at_ms,
           s.parent_session_key IS NULL
             AND EXISTS(SELECT 1 FROM report_settle_waiting w WHERE w.run_id=s.run_id)
         FROM sessions s JOIN runs x USING(run_id)
         JOIN reviews r USING(review_id) LEFT JOIN notification_native_failures f USING(session_key)
         WHERE s.provider='codex' AND r.state='open'
           AND EXISTS(SELECT 1 FROM settings_projects c WHERE c.origin=r.origin AND c.project_id=r.project_id)
         ORDER BY s.session_key>?1 DESC, s.session_key LIMIT 8",
    )?;
    let rows = statement.query_map([after.as_ref().map_or("", |id| id.as_str())], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<bool>>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, bool>(6)?,
        ))
    })?;
    let mut output = Vec::new();
    for row in rows {
        let (run, key, failure, cursor, archived, started_at_ms, idle_decides) = row?;
        let session = session::load(db, &Actor::local_operator(), parse(&run)?, parse(&key)?)?;
        let questions = crate::sessions::questions::active_async(db, &session)?;
        output.push(TrackedSession {
            session,
            questions,
            started_at_ms,
            idle_decides,
            known_failure: failure.as_deref().map(parse).transpose()?,
            child_cursor: cursor.map(|cursor| NativeChildCursor {
                cursor,
                archived: archived.unwrap_or(false),
            }),
        });
    }
    Ok(output)
}

/// Stores `turn` as the failed turn of `session` that a poll already reported.
pub(crate) fn record_failed_turn(
    db: &Connection,
    session: &SessionKey,
    turn: &TurnId,
) -> Result<(), Error> {
    db.execute(
        "INSERT INTO notification_native_failures VALUES(?1,?2)
             ON CONFLICT(session_key) DO UPDATE SET native_turn_id=excluded.native_turn_id
             WHERE native_turn_id<>excluded.native_turn_id",
        params![session.as_str(), turn.as_str()],
    )?;
    Ok(())
}
