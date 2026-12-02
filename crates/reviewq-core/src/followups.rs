//! Watching posted threads for replies and handing them back to the agent: the user's monitor of
//! a review, the batches of replies it collects, the private re-check the lead runs, and the
//! pages the screen reads.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::followups::{Enrollment, FollowupPreferences, ResultSummary};
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{GitSha, ResourceId, ReviewId, RunId};
use reviewq_protocol::reply::Page;
use reviewq_store::Schema;

pub(crate) use batches::{
    PendingCancel, adopt_resumed_turn, apply_batch_delivery, cancel_pending_batch, complete_batch,
    hold_batch, reserve_batch, settle_idle_batch, withdraw_manual_request,
};
pub use commands::{
    FollowupCommands, MonitorCommand, MonitorReceipt, MonitorReplay, MonitorRequest,
    OriginalMonitorRequest, Selection, UpdatePreferences, execute_monitor_command,
};
pub(crate) use completion::{assessment_errors, edit_errors, frozen};
pub(crate) use monitors::{
    active, archive_monitor, enrol_monitor, pause_monitor, pause_on_approval, resume_monitor,
    set_monitor_reason, start_monitor,
};
#[cfg(test)]
pub(crate) use observations::ObservationKind;
pub(crate) use observations::{
    add_reviewer_threads, adopt_remote, monitored_reviewers, require_known_threads, review_now,
    same_enrollment, save_selection, verified_threads,
};
pub use views::{MAX_SELECTED_NOTES, Preferences, project_preferences};
pub(crate) use views::{authorize, preferences};
pub use work::{
    CheckMember, ExecutingCheck, FollowupWorkerStore, MAX_FROZEN_OBSERVATIONS, PendingCheck,
    PreparedCheck, run_due_followups,
};

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::{Core, Error};

mod batches;
mod commands;
mod completion;
mod monitors;
mod observations;
mod views;
mod work;

/// The follow-up tables: the monitors, their threads and observations, the batches and their
/// results, the command receipts and the discovery schedule.
pub(crate) const SCHEMA: Schema = Schema::new("followups", &[include_str!("followups/tables.sql")]);

/// What follow-ups does for a caller: reads the preferences and a review's monitor, results and
/// assessments, as the API carries them.
pub struct Followups<'a> {
    pub(crate) core: &'a Core,
}

impl Followups<'_> {
    /// The automatic follow-up setting.
    pub async fn preferences(&self, actor: Actor) -> Result<Snapshot<FollowupPreferences>, Error> {
        views::read_preferences(self.core, actor).await
    }

    /// The review's monitor, its latest batches and results.
    pub async fn enrollment(
        &self,
        actor: Actor,
        review: ReviewId,
    ) -> Result<Snapshot<Enrollment>, Error> {
        views::read_enrollment(self.core, actor, review).await
    }

    /// One page of the review's results, from the route's path text and query.
    pub async fn results(
        &self,
        actor: Actor,
        review: &str,
        limit: Option<u16>,
        cursor: Option<String>,
    ) -> Result<Snapshot<Page<ResultSummary>>, Error> {
        views::read_results(self.core, actor, review, limit, cursor).await
    }

    /// One page of the review's assessments as the reply's JSON bytes, from the route's path
    /// text and query.
    pub async fn assessments(
        &self,
        actor: Actor,
        review: &str,
        limit: Option<u16>,
        cursor: Option<String>,
        through_batch_id: Option<ResourceId>,
        batch_id: Option<ResourceId>,
    ) -> Result<Vec<u8>, Error> {
        views::read_assessments(
            self.core,
            actor,
            review,
            limit,
            cursor,
            through_batch_id,
            batch_id,
        )
        .await
    }
}

impl Core {
    pub fn followups(&self) -> Followups<'_> {
        Followups { core: self }
    }
}

/// One monitored review and its exact current registration/configuration proof.
#[derive(Clone)]
pub struct MonitoredReview {
    pub review: ReviewId,
    pub run: RunId,
    pub identity: crate::providers::git_hosting::MrIdentity,
    pub generation: Revision,
    pub settings: Revision,
}

/// One tracked provider review and its current optional automatic monitor.
pub struct TrackedReview {
    pub review: ReviewId,
    pub identity: crate::providers::git_hosting::MrIdentity,
    pub settings: Revision,
    pub observed_before: EventCursor,
    pub monitor: Option<MonitoredReview>,
    pub discovery_head: Option<GitSha>,
}

pub trait FollowupObservationStore: Send + Sync {
    fn tracked_reviews(
        &self,
        after: Option<ReviewId>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Vec<TrackedReview>, Error>>;
    fn record_monitor_unavailable(
        &self,
        target: MonitoredReview,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn record_workflow_observation(
        &self,
        target: TrackedReview,
        observation: crate::providers::git_hosting::provider::WorkflowSnapshot,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn record_discovery_evidence(
        &self,
        target: TrackedReview,
        observation: Option<crate::providers::git_hosting::provider::DiscoveryEvidence>,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub async fn poll_monitored_reviews(
    store: &dyn FollowupObservationStore,
    source: &dyn crate::providers::git_hosting::provider::ReviewListing,
    after: Option<ReviewId>,
) -> Result<Option<ReviewId>, crate::Error> {
    const LIMIT: u16 = 8;
    let rows = store.tracked_reviews(after, LIMIT).await?;
    let next = (rows.len() == usize::from(LIMIT))
        .then(|| rows.last().map(|row| row.review.clone()))
        .flatten();
    for row in rows {
        let committed = if row.discovery_head.is_some() {
            let observation = match source.discovery_evidence(row.identity.clone()).await {
                Ok(observation) => Some(observation),
                Err(crate::Error::StaleRevision) => {
                    return Err(crate::Error::StaleRevision);
                }
                Err(_) => None,
            };
            store.record_discovery_evidence(row, observation).await
        } else {
            match source.workflow_snapshot(row.identity.clone()).await {
                Ok(observation) => store.record_workflow_observation(row, observation).await,
                Err(_) => match row.monitor {
                    Some(monitor) => store.record_monitor_unavailable(monitor).await,
                    None => continue,
                },
            }
        };
        if let Err(error) = committed
            && !matches!(error, crate::Error::StaleRevision | crate::Error::Conflict)
        {
            return Err(error);
        }
    }
    Ok(next)
}
