//! What Codex's attention poll keeps of its own: the failed turn of a session that a poll
//! already reported, written in the same write that records the poll's notifications.

use reviewq_core::providers::agents::provider::AgentStep;
use reviewq_protocol::ids::{SessionKey, TurnId};
use rusqlite::params;

/// The step that stores `turn`, when a poll found one, as the failed turn of `session` that it
/// reported; with none it writes nothing.
pub(super) fn record_failed_turn(session: SessionKey, turn: Option<TurnId>) -> AgentStep<()> {
    Box::new(move |db| {
        if let Some(turn) = turn {
            db.execute(
                "INSERT INTO notification_native_failures VALUES(?1,?2)
                     ON CONFLICT(session_key) DO UPDATE SET native_turn_id=excluded.native_turn_id
                     WHERE native_turn_id<>excluded.native_turn_id",
                params![session.as_str(), turn.as_str()],
            )?;
        }
        Ok(())
    })
}
