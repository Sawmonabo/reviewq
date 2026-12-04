//! Local review decisions and exact displayed checkpoint requests.

use serde::{Deserialize, Serialize};

use crate::api::queue::UnfinishedLookup;
use crate::ids::ResourceId;
use crate::ids::RunId;
use crate::ids::SessionKey;
use crate::ids::numbers::Revision;
use crate::ids::{CheckpointId, GitSha, PageCursor, ReviewId, SubmissionId};
use crate::labelled;
use crate::timestamp::Timestamp;

labelled!(
    Disposition {
        Reviewed => "reviewed",
        WaitingAuthor => "waiting_author",
        NeedsReview => "needs_review",
    }
);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalDecision {
    pub target: String,
    pub submission_id: SubmissionId,
    pub source_sha: GitSha,
    pub disposition: Disposition,
    /// The cursor an earlier call of the same request answered, when its ticket lookup had not
    /// finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
}

/// What a decision from the terminal came to: the decision saved, or a lookup of its target
/// ticket that has not finished.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum TerminalOutcome {
    Saved(DecisionResult),
    Unfinished(UnfinishedLookup),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct DecisionRequest {
    pub submission_id: SubmissionId,
    pub expected_revision: Revision,
    pub expected_settings_revision: Revision,
    pub source_sha: GitSha,
    pub checkpoint_id: Option<CheckpointId>,
    pub disposition: Disposition,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct CheckpointRequest {
    pub submission_id: SubmissionId,
    pub expected_revision: Revision,
    pub expected_settings_revision: Revision,
    pub source_sha: GitSha,
    pub checkpoint_id: CheckpointId,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DecisionView {
    pub disposition: Option<Disposition>,
    pub reviewed_sha: Option<GitSha>,
    pub reviewed_at: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DecisionResult {
    pub review_id: ReviewId,
    pub decision_revision: Revision,
    #[serde(flatten)]
    pub decision: DecisionView,
    pub checkpoint_id: Option<CheckpointId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Attention {
    pub source: Vec<ObservedAttention>,
    pub reports: Vec<ReportAttention>,
    pub sessions: Vec<SessionAttention>,
    pub followups: Vec<FollowupAttention>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FollowupAttention {
    pub run_id: RunId,
    pub batch_id: ResourceId,
    pub receipt_id: Option<ResourceId>,
    pub completed_at: Timestamp,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ObservedAttention {
    pub event_id: ResourceId,
    pub kind: String,
    pub label: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportAttention {
    pub run_id: RunId,
    pub receipt_id: ResourceId,
    pub attention_receipt_id: ResourceId,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SessionAttention {
    pub run_id: RunId,
    pub session_key: SessionKey,
    #[serde(flatten)]
    pub event: ObservedAttention,
}
