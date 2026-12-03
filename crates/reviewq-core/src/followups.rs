//! Watching posted threads for replies and handing them back to the agent: the user's monitor of
//! a review, the batches of replies it collects, the private re-check the lead runs, and the
//! pages the screen reads.

use reviewq_protocol::api::followups::{Enrollment, FollowupPreferences, ResultSummary};
use reviewq_protocol::ids::{ResourceId, ReviewId};
use reviewq_protocol::reply::Page;
use reviewq_store::Schema;

pub(crate) use batches::{
    adopt_resumed_turn, apply_batch_delivery, complete_batch, hold_batch, hold_executing_batch,
    reserve_batch, resume_batch, settle_idle_batch,
};
pub(crate) use checks::{FrozenManifest, LEAD_CONTEXT_READY};
pub use commands::{
    MonitorCommand, MonitorReceipt, MonitorReplay, MonitorRequest, OriginalMonitorRequest,
    Selection, project_receipt, selection,
};
pub(crate) use completion::{assessment_errors, edit_errors, frozen, mark_result_read};
pub(crate) use monitors::archive_monitor;
#[cfg(test)]
pub(crate) use observations::ObservationKind;
pub(crate) use observations::monitored_reviewers;
pub use polling::MonitoredReview;
pub(crate) use views::preferences;
pub use views::{MAX_SELECTED_NOTES, Preferences, project_preferences};

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::{Core, Error};

mod batches;
mod checks;
pub mod command_bounds;
mod commands;
mod completion;
mod monitors;
mod observations;
mod polling;
mod preferences;
#[cfg(test)]
mod tests;
mod views;

/// The follow-up tables: the monitors, their threads and observations, the batches and their
/// results, the command receipts and the discovery schedule.
pub(crate) const SCHEMA: Schema = Schema::new(
    "followups",
    &[
        include_str!("followups/tables.sql"),
        include_str!("followups/arrival_rule.sql"),
    ],
);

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
