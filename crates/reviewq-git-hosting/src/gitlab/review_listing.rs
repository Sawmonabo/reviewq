//! GitLab's half of finding and listing merge requests.

use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::provider::{
    AuthenticatedReviewHead, DiscoveryEvidence, HistoryCandidate, MergeRequestAddress,
    ProjectHistoryPage, ReviewList, ReviewListing, ReviewPage, ReviewTarget, UnverifiedTrack,
    WorkflowSnapshot,
};
use reviewq_core::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::queue::MatchedReview;
use reviewq_core::settings::read_checkout;
use reviewq_core::settings::workspace::CheckoutBinding;

use super::client::GitLab;
use super::merge_requests::{Listing, MergeRequest};

impl ReviewListing for GitLab {
    fn verify_launch_checkout(
        &self,
        project: ConfiguredProject,
        checkout: CheckoutBinding,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            // Git not answering in time is told apart from GitLab not answering.
            let (observed, remote) =
                read_checkout(&checkout.root)
                    .await
                    .map_err(|error| match error {
                        Error::Unavailable => Error::GitUnanswered,
                        error => error,
                    })?;
            if observed != checkout {
                return Err(Error::Conflict);
            }
            self.verify_checkout_remote(project, remote).await?;
            Ok(())
        })
    }

    fn review(&self, identity: MrIdentity) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        Box::pin(async move {
            if identity.origin() != &self.identity {
                return Err(Error::NotFound);
            }
            let mr = self
                .merge_request(identity.project_id(), identity.iid())
                .await?;
            let path = self.row_path(identity.project_id(), &mr).await?;
            self.review(identity.project_id(), &path, mr)
                .await?
                .ok_or(Error::Unavailable)
        })
    }

    fn trackable_review(
        &self,
        projects: Vec<ConfiguredProject>,
        canonical_url: String,
    ) -> BoxFuture<'_, Result<UnverifiedTrack, Error>> {
        Box::pin(self.track_url(projects, canonical_url))
    }

    fn authenticated_review_head(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<AuthenticatedReviewHead, Error>> {
        Box::pin(self.read_authenticated_review_head(identity))
    }

    fn workflow_snapshot(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<WorkflowSnapshot, Error>> {
        Box::pin(self.read_workflow_snapshot(identity))
    }

    fn discovery_evidence(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<DiscoveryEvidence, Error>> {
        Box::pin(self.read_discovery_evidence(identity))
    }

    fn project_path(&self, project: ConfiguredProject) -> BoxFuture<'_, Result<String, Error>> {
        Box::pin(async move {
            if project.origin != self.identity {
                return Err(Error::InvalidRequest);
            }
            Ok(self.project(&project.project_id).await?.path_with_namespace)
        })
    }

    /// GitLab lists a merge request it is merging apart from the others, so one that moves
    /// between the two lists while they are read is in neither.
    fn review_page(
        &self,
        project: ConfiguredProject,
        path: String,
        list: ReviewList,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ReviewPage, Error>> {
        Box::pin(self.review_page(project, path, list, seek))
    }

    fn project_history_page(
        &self,
        project: ConfiguredProject,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ProjectHistoryPage, Error>> {
        Box::pin(self.history_page(project, seek))
    }

    fn project_latest_update(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>> {
        Box::pin(async move {
            if project.origin != self.identity {
                return Err(Error::InvalidRequest);
            }
            let page = self
                .merge_request_page(&project.project_id, 1, 1, "all", Listing::Updated)
                .await??;
            page.rows
                .first()
                .map(MergeRequest::updated_at_ms)
                .transpose()
        })
    }

    fn verify_history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> BoxFuture<'_, Result<Vec<MatchedReview>, Error>> {
        Box::pin(self.history_candidates(project, candidates))
    }

    fn resolve(
        &self,
        projects: Vec<ConfiguredProject>,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        Box::pin(self.read_address(projects, address))
    }

    fn named(&self, target: &str) -> Result<ReviewTarget, Error> {
        self.named(target)
    }

    /// GitLab's rate limit is per origin.
    fn rate_pause(&self) -> Duration {
        self.http.paused_for(&self.origin)
    }
}
