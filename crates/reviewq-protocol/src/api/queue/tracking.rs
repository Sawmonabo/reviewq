//! The track request and its reply.

use serde::{Deserialize, Serialize};

use crate::Success;
use crate::ids::numbers::Revision;
use crate::ids::provider::{MergeRequestIid, ProjectId};
use crate::ids::{GitSha, ReviewId};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct TrackReviewRequest {
    pub expected_revision: Revision,
    pub url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TrackedReview {
    pub review_id: ReviewId,
    pub project_id: ProjectId,
    pub iid: MergeRequestIid,
    pub source_sha: GitSha,
}

pub type TrackReviewResponse = Success<TrackedReview>;
