//! The saved line of launches: each launch is kept here from the moment it enters ReviewQ's
//! line until it ends, so a restart enters it again instead of losing it. A launch cancelled
//! while it waited keeps its row with `request` set to JSON `null`: it is no longer in line,
//! it cannot be claimed, and a later save of the same submission is refused, until the row is
//! pruned `CANCELLED_KEPT_MS` after the launch entered the line, past the day a page or an
//! agent may still send its start again.

use reviewq_protocol::ids::{ReviewId, SubmissionId};
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::{authorize, previous};
use crate::Core;
use crate::access::{Actor, AppError};
use crate::launch::{LaunchDoor, LaunchRecord, LaunchRequest, QueuedCancel, QueuedLaunch};
use crate::sqlite::queue::parse;
use crate::sqlite::workspace::actor_key;

/// How long a cancelled launch's row is kept, from when the launch entered the line.
const CANCELLED_KEPT_MS: i64 = 2 * 24 * 60 * 60 * 1000;

pub(super) async fn enter(
    store: &Core,
    actor: Actor,
    request: LaunchRequest,
) -> Result<i64, AppError> {
    store
        .store()
        .write(move |tx| {
            let db = &**tx;
            authorize(db, &actor, &request.review)?;
            let entered_at_ms = unix_millis().ok_or(AppError::Internal)?;
            db.execute(
                "DELETE FROM launch_queue WHERE request='null' AND entered_at_ms<?1",
                [entered_at_ms.saturating_sub(CANCELLED_KEPT_MS)],
            )?;
            let key = actor_key(&actor);
            let saved: Option<(String, Vec<u8>, i64, bool)> = db
                .query_row(
                    "SELECT review_id, request_digest, entered_at_ms, request='null'
                     FROM launch_queue WHERE actor=?1 AND submission_id=?2",
                    params![key.as_slice(), request.submission.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            if let Some((review, digest, entered_at_ms, cancelled)) = saved {
                if cancelled || review != request.review.as_str() || digest != request.digest {
                    return Err(AppError::Conflict);
                }
                return Ok(entered_at_ms);
            }
            db.execute(
                "INSERT INTO launch_queue(actor,submission_id,review_id,request_digest,door,request,
                    entered_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    key.as_slice(),
                    request.submission.as_str(),
                    request.review.as_str(),
                    request.digest.as_slice(),
                    door_label(request.door),
                    request.request,
                    entered_at_ms,
                ],
            )?;
            Ok(entered_at_ms)
        })
        .await
}

pub(super) async fn leave(
    store: &Core,
    actor: Actor,
    submission: SubmissionId,
) -> Result<(), AppError> {
    store
        .store()
        .write(move |tx| {
            tx.execute(
                "DELETE FROM launch_queue WHERE actor=?1 AND submission_id=?2
                   AND request<>'null'",
                params![actor_key(&actor).as_slice(), submission.as_str()],
            )?;
            Ok(())
        })
        .await
}

/// Cancels the launch `submission` of `actor` saved in line, unless its attempt is saved.
pub(super) async fn cancel(
    store: &Core,
    actor: Actor,
    submission: SubmissionId,
) -> Result<QueuedCancel, AppError> {
    store
        .store()
        .write(move |tx| {
            if previous(tx, &actor, None, &submission, None)?.is_some() {
                return Ok(QueuedCancel::Claimed);
            }
            let changed = tx.execute(
                "UPDATE launch_queue SET request='null'
                 WHERE actor=?1 AND submission_id=?2 AND request<>'null'",
                params![actor_key(&actor).as_slice(), submission.as_str()],
            )?;
            Ok(if changed == 1 {
                QueuedCancel::Cancelled
            } else {
                QueuedCancel::Missing
            })
        })
        .await
}

/// Whether the launch `submission` of `actor` was cancelled while it waited.
pub(super) fn cancelled(
    db: &Connection,
    actor: &Actor,
    submission: &SubmissionId,
) -> Result<bool, AppError> {
    Ok(db
        .query_row(
            "SELECT 1 FROM launch_queue
             WHERE actor=?1 AND submission_id=?2 AND request='null'",
            params![actor_key(actor).as_slice(), submission.as_str()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Every saved launch, earliest first, with the actor that saved it. Only the operator and
/// the agent can save one (`authorize` refuses a native session), and recovery removes any
/// other.
pub(super) async fn list(store: &Core) -> Result<Vec<QueuedLaunch>, AppError> {
    store
        .store()
        .read(|db| {
            let mut query = db.prepare(
                "SELECT actor, submission_id, review_id, request_digest, door, request
                 FROM launch_queue WHERE request<>'null' ORDER BY entered_at_ms, submission_id",
            )?;
            let mut rows = query.query([])?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let door = match row.get::<_, String>(4)?.as_str() {
                    "dashboard" => LaunchDoor::Dashboard,
                    _ => LaunchDoor::Agent,
                };
                let saved: Vec<u8> = row.get(0)?;
                let Some(actor) = ACTORS
                    .map(|actor| actor())
                    .into_iter()
                    .find(|actor| actor_key(actor) == saved.as_slice())
                else {
                    continue;
                };
                let digest: Vec<u8> = row.get(3)?;
                found.push(QueuedLaunch {
                    actor,
                    request: LaunchRequest {
                        review: parse(&row.get::<_, String>(2)?)?,
                        submission: parse(&row.get::<_, String>(1)?)?,
                        digest: digest.try_into().map_err(|_| AppError::Internal)?,
                        door,
                        request: row.get(5)?,
                    },
                });
            }
            Ok(found)
        })
        .await
}

/// The attempt of `submission`, or else its saved place in line, in one read.
pub(super) async fn record(
    store: &Core,
    actor: Actor,
    review: Option<ReviewId>,
    submission: SubmissionId,
) -> Result<LaunchRecord, AppError> {
    store
        .store()
        .read(move |db| {
            if let Some(found) = previous(db, &actor, review.as_ref(), &submission, None)? {
                return Ok(LaunchRecord::Saved(Box::new(found)));
            }
            let queued: Option<(String, i64)> = db
                .query_row(
                    "SELECT review_id, entered_at_ms FROM launch_queue
                     WHERE actor=?1 AND submission_id=?2 AND request<>'null'",
                    params![actor_key(&actor).as_slice(), submission.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(match queued {
                Some((queued, entered_at_ms))
                    if review
                        .as_ref()
                        .is_none_or(|review| review.as_str() == queued) =>
                {
                    LaunchRecord::Queued(entered_at_ms)
                }
                _ => LaunchRecord::Unknown,
            })
        })
        .await
}

fn door_label(door: LaunchDoor) -> &'static str {
    match door {
        LaunchDoor::Dashboard => "dashboard",
        LaunchDoor::Agent => "agent",
    }
}

/// The actors that can save a launch in line.
pub(super) const ACTORS: [fn() -> Actor; 2] = [Actor::local_operator, Actor::agent];

#[cfg(test)]
mod tests;
