//! Reading a launch wherever it is, and entering again at startup the launches a restart
//! found saved in line.

use std::sync::Arc;

use reviewq_app::access::{Actor, AppError};
use reviewq_app::events::Snapshot;
use reviewq_app::launch::{self as app, LaunchRecord};
use reviewq_domain::identity::{ReviewId, SubmissionId};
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
    /// Waiting for a slot since then, in Unix milliseconds.
    Queued(i64),
    /// Holding a slot, in line since then: being checked or claimed.
    Starting(i64),
    /// Ended with nothing saved, for this reason.
    Refused(AppError),
    /// Never entered, or ended unsaved so long ago that the reason is gone.
    Unknown,
}

impl Unsaved {
    /// Where a launch is, from its stage in the line.
    pub(in crate::entry) fn of(stage: app::LaunchStage, since_ms: i64) -> Self {
        match stage {
            app::LaunchStage::Queued => Self::Queued(since_ms),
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
) -> Result<Found, AppError> {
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
            LaunchRecord::Queued(since_ms) => Unsaved::Queued(since_ms),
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

/// Once the service is operational, enters again, in the order they first entered, the
/// launches a restart found saved in line, each rebuilt from its saved request as its door
/// reads a new one. A launch that cannot be rebuilt or entered leaves the saved line with one
/// line in the journal, so none stays queued forever.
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
    let saved = match entry.store.queued_launches().await {
        Ok(saved) => saved,
        Err(error) => {
            eprintln!("ReviewQ could not read its saved line of launches: {error}.");
            return;
        }
    };
    for app::QueuedLaunch { actor, request, .. } in saved {
        let submission = request.submission.clone();
        let entered = match rebuild(&request) {
            Ok(command) => execute(&entry, actor.clone(), command).await,
            Err(error) => Err(error),
        };
        let reason = match entered {
            Ok(Started::Lined(_)) => continue,
            Ok(Started::Saved(_)) => "its attempt was saved already".to_owned(),
            Err(error) => error.to_string(),
        };
        eprintln!("Launch {submission} saved in line was not entered again ({reason}).");
        if entry.store.dequeue_launch(actor, submission).await.is_err() {
            eprintln!("It stays in the saved line until the next start.");
        }
    }
}

/// The command `request` was saved for, read as its door reads a new request.
fn rebuild(request: &app::LaunchRequest) -> Result<LaunchCommand, AppError> {
    let command = match request.door {
        app::LaunchDoor::Dashboard => dashboard_command(request.request.as_bytes())?,
        app::LaunchDoor::Agent => agent_command(&request.request, request.review.clone())?,
    };
    let digest: [u8; 32] = Sha256::digest(&command.request).into();
    if digest != request.digest
        || command.review != request.review
        || command.submission != request.submission
    {
        return Err(AppError::Conflict);
    }
    Ok(command)
}
