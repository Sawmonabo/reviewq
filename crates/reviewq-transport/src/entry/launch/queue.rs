//! Reading a launch wherever it is, and entering again at startup the launches a restart
//! found saved in line.

use std::sync::Arc;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::access::Actor;
use reviewq_core::events::Snapshot;
use reviewq_core::launch::{self as app, LaunchRecord};
use reviewq_protocol::ids::{ReviewId, SubmissionId};
use reviewq_utils::text::with_full_stop;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::{LaunchCommand, Started, dashboard_command, execute, reconcile};
use crate::entry::mcp::agent_command;
use crate::entry::{Entry, StartupState};

/// What is known of one launch.
pub(in crate::entry) enum Found {
    /// Its saved attempt, with what the host proves of an uncertain one recorded.
    Saved(Box<Snapshot<app::LaunchReceipt>>),
    Unsaved(Unsaved),
}

/// A launch with no saved attempt.
pub(in crate::entry) enum Unsaved {
    /// Waiting for a slot since then, in Unix milliseconds, and waiting out this cause when a
    /// passing failure holds it.
    Queued(i64, Option<app::Cause>),
    /// Holding a slot, in line since then: being checked or claimed.
    Starting(i64),
    /// Ended with nothing saved, for this reason.
    Refused(Error),
    /// Never entered, or ended unsaved so long ago that the reason is gone.
    Unknown,
}

impl Unsaved {
    /// Where a launch is, from its stage in the line.
    pub(in crate::entry) fn of(stage: app::LaunchStage, since_ms: i64) -> Self {
        match stage {
            app::LaunchStage::Queued(cause) => Self::Queued(since_ms, cause),
            app::LaunchStage::Withdrawn => Self::Unknown,
            app::LaunchStage::Ended(ended) => match *ended {
                Err(error) => Self::Refused(error),
                // One that just ended saved is read from the store on the next read.
                Ok(_) => Self::Starting(since_ms),
            },
            app::LaunchStage::Running => Self::Starting(since_ms),
        }
    }
}

/// The launch `submission` of `actor` for `review`: its saved attempt, then where the line
/// holds it, then its saved place in line. The attempt and the saved place are read at one
/// moment before the line, and a launch leaves the line before its saved place, which it
/// keeps until after its attempt is saved, so a launch that saves and ends between the reads
/// is still found in one of them.
pub(in crate::entry) async fn find(
    entry: &Entry,
    actor: Actor,
    review: &ReviewId,
    submission: &SubmissionId,
) -> Result<Found, Error> {
    let record = entry
        .store
        .launch_record(actor.clone(), Some(review.clone()), submission.clone())
        .await?;
    if let LaunchRecord::Saved(found) = record {
        return Ok(Found::Saved(Box::new(
            reconcile(entry, actor, *found).await?,
        )));
    }
    let unsaved = match entry.launches.stage(&actor, review, submission) {
        Some(app::InLine { stage, since_ms }) => Unsaved::of(stage, since_ms),
        None => match record {
            LaunchRecord::Queued(since_ms) => Unsaved::Queued(since_ms, None),
            _ => Unsaved::Unknown,
        },
    };
    if !matches!(unsaved, Unsaved::Starting(_)) {
        return Ok(Found::Unsaved(unsaved));
    }
    Ok(
        match entry
            .store
            .launch_receipt(
                actor.clone(),
                Some(review.clone()),
                submission.clone(),
                None,
            )
            .await?
        {
            Some(found) => Found::Saved(Box::new(reconcile(entry, actor, found).await?)),
            None => Found::Unsaved(unsaved),
        },
    )
}

/// How long `resume_saved` first waits before another round, after one that left launches it
/// could not enter for a passing reason; each later wait doubles, up to `LAST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_secs(2);
const LAST_PAUSE: Duration = Duration::from_secs(60);

/// Once the service is operational, enters again, in the order they first entered, the
/// launches a restart found saved in line, each rebuilt from its saved request as its door
/// reads a new one. One refused for good leaves the saved line with one line in the journal:
/// it cannot be rebuilt, or entering it failed as no retry changes (`Error::retryable` says which).
/// One refused for a passing reason, such as a busy store, stays saved and is entered in a
/// later round, and so is the whole line when it cannot be read, until every one is in line.
/// A launch entered already in an earlier round is joined, which starts nothing.
pub(in crate::entry) async fn resume_saved(
    entry: Arc<Entry>,
    mut startup: watch::Receiver<StartupState>,
) {
    if startup
        .wait_for(|state| *state == StartupState::Operational)
        .await
        .is_err()
    {
        return;
    }
    let (mut pause, mut waited) = (FIRST_PAUSE, false);
    loop {
        if entry.launches.stopping() {
            return;
        }
        let left = match entry.store.queued_launches().await {
            Ok(saved) => Ok(enter_saved(&entry, saved).await),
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
        if entry
            .launches
            .unless_stopping(tokio::time::sleep(pause))
            .await
            .is_none()
        {
            return;
        }
        pause = (pause * 2).min(LAST_PAUSE);
    }
}

/// Enters each of `saved` again and returns how many stay saved for a later round.
async fn enter_saved(entry: &Entry, saved: Vec<app::QueuedLaunch>) -> usize {
    let mut left = 0;
    for app::QueuedLaunch { actor, request } in saved {
        if entry.launches.stopping() {
            return left + 1;
        }
        let submission = request.submission.clone();
        let entered = match rebuild(&request) {
            Ok(command) => execute(entry, actor.clone(), command).await,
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
        if entry.store.dequeue_launch(actor, submission).await.is_err() {
            left += 1;
        }
    }
    left
}

/// The command `request` was saved for, read as its door reads a new request.
fn rebuild(request: &app::LaunchRequest) -> Result<LaunchCommand, Error> {
    let command = match request.door {
        app::LaunchDoor::Dashboard => dashboard_command(request.request.as_bytes())?,
        app::LaunchDoor::Agent => agent_command(&request.request, request.review.clone())?,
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
