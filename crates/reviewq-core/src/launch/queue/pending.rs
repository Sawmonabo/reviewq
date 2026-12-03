//! The saved line of launches: each launch is kept here from the moment it enters ReviewQ's
//! line until it ends, so a restart enters it again instead of losing it. A launch cancelled
//! while it waited keeps its row, `cancelled` and without its request: it is no longer in line,
//! it cannot be claimed, and a later save of the same submission is refused, until the row is
//! pruned `CANCELLED_KEPT_MS` after the launch entered the line, past the day a page or an
//! agent may still send its start again.

use std::time::Duration;

use reviewq_protocol::ids::{ReviewId, SubmissionId};
use reviewq_protocol::labelled;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::text::with_full_stop;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::LaunchStore;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::launch::attempts::LaunchReceipt;
use crate::launch::receipts::{authorize, previous};
use crate::launch::{LaunchCommand, Started, execute};
use crate::rows::parse;
use crate::{Core, Error};

/// The actors that can save a launch in line.
pub(in crate::launch) const ACTORS: [fn() -> Actor; 2] = [Actor::local_operator, Actor::agent];

/// How long a cancelled launch's row is kept, from when the launch entered the line.
const CANCELLED_KEPT_MS: i64 = 2 * 24 * 60 * 60 * 1000;

/// How long `resume_saved` first waits before another round, after one that left launches it
/// could not enter for a passing reason; each later wait doubles, up to `LAST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_secs(2);
const LAST_PAUSE: Duration = Duration::from_secs(60);

labelled!(
    /// Who a launch came from, so one saved in line is rebuilt as a request of that
    /// requester, by the actor it admits: the dashboard's start, by the local operator, or the
    /// `start_review` tool, by the agent actor.
    LaunchRequester { Dashboard => "dashboard", Agent => "agent" }
);

/// A launch as the line saves it before it waits: `request` holds the canonical bytes of the
/// requester's request, whose SHA-256 is `digest`.
#[derive(Clone)]
pub(in crate::launch) struct LaunchRequest {
    pub review: ReviewId,
    pub submission: SubmissionId,
    pub digest: [u8; 32],
    pub requester: LaunchRequester,
    pub request: String,
}

/// A launch saved in line, as startup finds it.
pub(in crate::launch) struct QueuedLaunch {
    pub actor: Actor,
    pub request: LaunchRequest,
}

/// What the store holds of a submission: its attempt, or else its place in line.
pub(in crate::launch) enum LaunchRecord {
    Saved(Box<Snapshot<LaunchReceipt>>),
    /// In line since then, in Unix milliseconds, and not claimed yet.
    Queued(i64),
    Unknown,
}

/// What cancelling a launch saved in line found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::launch) enum QueuedCancel {
    Cancelled,
    /// Its attempt is saved: it may have started.
    Claimed,
    /// Not in the saved line, or cancelled already.
    Missing,
}

/// Once the service is operational, enters again, in the order they first entered, the
/// launches a restart found saved in line, each rebuilt from its saved request as its
/// requester reads a new one. One refused for good leaves the saved line with one line in the
/// journal: it cannot be rebuilt, or entering it failed as no retry changes
/// (`Error::retryable` says which). One refused for a passing reason, such as a busy store,
/// stays saved and is entered in a later round, and so is the whole line when it cannot be
/// read, until every one is in line. A launch entered already in an earlier round is joined,
/// which starts nothing.
pub(in crate::launch) async fn resume_saved(core: &Core) {
    let state = &core.0.launch;
    let (mut pause, mut waited) = (FIRST_PAUSE, false);
    loop {
        if state.queue.stopping() {
            return;
        }
        let left = match core.queued_launches().await {
            Ok(saved) => Ok(enter_saved(core, saved).await),
            Err(error) => Err(error),
        };
        if left.as_ref().is_ok_and(|left| *left == 0) {
            if waited {
                eprintln!("Every launch saved in line is in line again.");
            }
            return;
        }
        if !waited {
            match left {
                Ok(left) => eprintln!(
                    "{left} launches saved in line could not enter it again yet; ReviewQ tries again by itself."
                ),
                Err(error) => eprintln!(
                    "ReviewQ could not read its saved line of launches yet. {} It tries again by itself.",
                    with_full_stop(&error.to_string())
                ),
            }
            waited = true;
        }
        // A service that stops enters the rest at its next start.
        if state
            .queue
            .unless_stopping(tokio::time::sleep(pause))
            .await
            .is_none()
        {
            return;
        }
        pause = (pause * 2).min(LAST_PAUSE);
    }
}

pub(in crate::launch) async fn enter(
    store: &Core,
    actor: Actor,
    request: LaunchRequest,
) -> Result<i64, Error> {
    store
        .store()
        .write(move |tx| {
            let db = &**tx;
            authorize(db, &actor, &request.review)?;
            let entered_at_ms = unix_millis().ok_or(Error::Internal)?;
            db.execute(
                "DELETE FROM launch_queue WHERE state='cancelled' AND entered_at_ms<?1",
                [entered_at_ms.saturating_sub(CANCELLED_KEPT_MS)],
            )?;
            let key = actor.key();
            let saved: Option<(String, Vec<u8>, i64, bool)> = db
                .query_row(
                    "SELECT review_id, request_digest, entered_at_ms, state='cancelled'
                     FROM launch_queue WHERE actor=?1 AND submission_id=?2",
                    params![key.as_slice(), request.submission.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            if let Some((review, digest, entered_at_ms, cancelled)) = saved {
                if cancelled || review != request.review.as_str() || digest != request.digest {
                    return Err(Error::Conflict);
                }
                return Ok(entered_at_ms);
            }
            db.execute(
                "INSERT INTO launch_queue(actor,submission_id,review_id,request_digest,requester,request,
                    state,entered_at_ms) VALUES (?1,?2,?3,?4,?5,?6,'waiting',?7)",
                params![
                    key.as_slice(),
                    request.submission.as_str(),
                    request.review.as_str(),
                    request.digest.as_slice(),
                    request.requester.as_str(),
                    request.request,
                    entered_at_ms,
                ],
            )?;
            Ok(entered_at_ms)
        })
        .await
}

pub(in crate::launch) async fn leave(
    store: &Core,
    actor: Actor,
    submission: SubmissionId,
) -> Result<(), Error> {
    store
        .store()
        .write(move |tx| {
            tx.execute(
                "DELETE FROM launch_queue WHERE actor=?1 AND submission_id=?2
                   AND state='waiting'",
                params![actor.key().as_slice(), submission.as_str()],
            )?;
            Ok(())
        })
        .await
}

/// Cancels the launch `submission` of `actor` saved in line, unless its attempt is saved.
pub(in crate::launch) async fn cancel(
    store: &Core,
    actor: Actor,
    submission: SubmissionId,
) -> Result<QueuedCancel, Error> {
    store
        .store()
        .write(move |tx| {
            if previous(tx, &actor, None, &submission, None)?.is_some() {
                return Ok(QueuedCancel::Claimed);
            }
            let changed = tx.execute(
                "UPDATE launch_queue SET state='cancelled',request=NULL
                 WHERE actor=?1 AND submission_id=?2 AND state='waiting'",
                params![actor.key().as_slice(), submission.as_str()],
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
pub(in crate::launch) fn cancelled(
    db: &Connection,
    actor: &Actor,
    submission: &SubmissionId,
) -> Result<bool, Error> {
    Ok(db
        .query_row(
            "SELECT 1 FROM launch_queue
             WHERE actor=?1 AND submission_id=?2 AND state='cancelled'",
            params![actor.key().as_slice(), submission.as_str()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Every saved launch, earliest first, with the actor that saved it. Only the operator and
/// the agent can save one (`authorize` refuses an agent session), and recovery removes any
/// other.
pub(in crate::launch) async fn list(store: &Core) -> Result<Vec<QueuedLaunch>, Error> {
    store
        .store()
        .read(|db| {
            let mut query = db.prepare(
                "SELECT actor, submission_id, review_id, request_digest, requester, request
                 FROM launch_queue WHERE state='waiting' ORDER BY entered_at_ms, submission_id",
            )?;
            let mut rows = query.query([])?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let requester = match row.get::<_, String>(4)?.as_str() {
                    "dashboard" => LaunchRequester::Dashboard,
                    _ => LaunchRequester::Agent,
                };
                let saved: Vec<u8> = row.get(0)?;
                let Some(actor) = ACTORS
                    .map(|actor| actor())
                    .into_iter()
                    .find(|actor| actor.key() == saved.as_slice())
                else {
                    continue;
                };
                let digest: Vec<u8> = row.get(3)?;
                found.push(QueuedLaunch {
                    actor,
                    request: LaunchRequest {
                        review: parse(&row.get::<_, String>(2)?)?,
                        submission: parse(&row.get::<_, String>(1)?)?,
                        digest: digest.try_into().map_err(|_| Error::Internal)?,
                        requester,
                        request: row.get(5)?,
                    },
                });
            }
            Ok(found)
        })
        .await
}

/// The attempt of `submission`, or else its saved place in line, in one read.
pub(in crate::launch) async fn record(
    store: &Core,
    actor: Actor,
    review: Option<ReviewId>,
    submission: SubmissionId,
) -> Result<LaunchRecord, Error> {
    store
        .store()
        .read(move |db| {
            if let Some(found) = previous(db, &actor, review.as_ref(), &submission, None)? {
                return Ok(LaunchRecord::Saved(Box::new(found)));
            }
            let queued: Option<(String, i64)> = db
                .query_row(
                    "SELECT review_id, entered_at_ms FROM launch_queue
                     WHERE actor=?1 AND submission_id=?2 AND state='waiting'",
                    params![actor.key().as_slice(), submission.as_str()],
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

/// Enters each of `saved` again and returns how many stay saved for a later round.
async fn enter_saved(core: &Core, saved: Vec<QueuedLaunch>) -> usize {
    let state = &core.0.launch;
    let mut left = 0;
    for QueuedLaunch { actor, request } in saved {
        if state.queue.stopping() {
            return left + 1;
        }
        let submission = request.submission.clone();
        let entered = match rebuild(&request) {
            Ok(command) => execute(core, actor.clone(), command).await,
            Err(error) => Err(error),
        };
        let reason = match entered {
            Ok(Started::Lined(_)) => continue,
            Ok(Started::Saved(_)) => "Its attempt was saved already.".to_owned(),
            Err(error) if error.retryable() => {
                left += 1;
                continue;
            }
            Err(error) => with_full_stop(&error.to_string()),
        };
        eprintln!("Launch {submission} saved in line was not entered again. {reason}");
        if core.dequeue_launch(actor, submission).await.is_err() {
            left += 1;
        }
    }
    left
}

/// The command `request` was saved for, read as its requester reads a new request.
fn rebuild(request: &LaunchRequest) -> Result<LaunchCommand, Error> {
    let command = match request.requester {
        LaunchRequester::Dashboard => LaunchCommand::from_dashboard(request.request.as_bytes())?,
        LaunchRequester::Agent => {
            let args = serde_json::from_str(&request.request).map_err(|_| Error::InvalidRequest)?;
            LaunchCommand::from_tool(args, request.review.clone())?
        }
    };
    let digest: [u8; 32] = Sha256::digest(&command.request).into();
    if digest != request.digest
        || command.review != request.review
        || command.submission != request.submission
    {
        return Err(Error::Conflict);
    }
    Ok(command)
}
