//! The saved line of launches: each launch is kept here from the moment it enters ReviewQ's
//! line until it ends, so a restart enters it again instead of losing it.

use reviewq_app::access::{Actor, AppError};
use reviewq_app::launch::{LaunchDoor, LaunchRecord, LaunchRequest, QueuedLaunch};
use reviewq_domain::identity::{ReviewId, SubmissionId};
use rusqlite::{OptionalExtension, params};

use super::{authorize, previous};
use crate::events::now_ms;
use crate::queue::parse;
use crate::workspace::actor_key;
use crate::{SqliteStore, StoreError};

pub(super) async fn enter(
    store: &SqliteStore,
    actor: Actor,
    request: LaunchRequest,
) -> Result<i64, AppError> {
    store
        .write(move |tx| {
            let db = &tx.sql;
            authorize(db, &actor, &request.review)?;
            let key = actor_key(&actor);
            let saved: Option<(String, Vec<u8>, i64)> = db
                .query_row(
                    "SELECT review_id, request_digest, entered_at_ms FROM launch_queue
                     WHERE actor=?1 AND submission_id=?2",
                    params![key.as_slice(), request.submission.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((review, digest, entered_at_ms)) = saved {
                if review != request.review.as_str() || digest != request.digest {
                    return Err(AppError::Conflict.into());
                }
                return Ok(entered_at_ms);
            }
            let entered_at_ms = now_ms()?;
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
        .map_err(StoreError::app)
}

pub(super) async fn leave(
    store: &SqliteStore,
    actor: Actor,
    submission: SubmissionId,
) -> Result<(), AppError> {
    store
        .write(move |tx| {
            tx.sql.execute(
                "DELETE FROM launch_queue WHERE actor=?1 AND submission_id=?2",
                params![actor_key(&actor).as_slice(), submission.as_str()],
            )?;
            Ok(())
        })
        .await
        .map_err(StoreError::app)
}

/// Every saved launch, earliest first, with the actor that saved it. Only the operator and
/// the agent can save one (`authorize` refuses a native session), and recovery removes any
/// other.
pub(super) async fn list(store: &SqliteStore) -> Result<Vec<QueuedLaunch>, AppError> {
    store
        .read(|db| {
            let mut query = db.prepare(
                "SELECT actor, submission_id, review_id, request_digest, door, request,
                   entered_at_ms FROM launch_queue ORDER BY entered_at_ms, submission_id",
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
                    entered_at_ms: row.get(6)?,
                });
            }
            Ok(found)
        })
        .await
        .map_err(StoreError::app)
}

/// The attempt of `submission`, or else its saved place in line, in one read.
pub(super) async fn record(
    store: &SqliteStore,
    actor: Actor,
    review: Option<ReviewId>,
    submission: SubmissionId,
) -> Result<LaunchRecord, AppError> {
    store
        .read(move |db| {
            if let Some(found) = previous(db, &actor, review.as_ref(), &submission, None)? {
                return Ok(LaunchRecord::Saved(Box::new(found)));
            }
            let queued: Option<(String, i64)> = db
                .query_row(
                    "SELECT review_id, entered_at_ms FROM launch_queue
                     WHERE actor=?1 AND submission_id=?2",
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
        .map_err(StoreError::app)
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
