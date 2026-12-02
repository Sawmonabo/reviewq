//! Bounded selected-thread enrollment and outcome projections.

use serde::Serialize;

use crate::api::reports::FindingConclusion;
use crate::ids::ReviewId;
use crate::ids::numbers::{Revision, SafeCount};
use crate::ids::provider::UpstreamIdDto;
use crate::ids::{GitSha, PageCursor, ResourceId, RunId, SubmissionId};
use crate::labelled;
use crate::reply::Page;
use crate::reply::Success;
use crate::timestamp::Timestamp;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FollowupPreferences {
    pub automatic: bool,
    #[schemars(range(min = 1, max = 8))]
    pub auto_review_concurrency: u8,
    pub revision: Revision,
}

labelled!(
    MonitorState {
        Enabled => "enabled",
        Paused => "paused",
        Archived => "archived",
    }
);

labelled!(
    /// Why an automatic monitor stopped watching; the API carries it as the monitor's `reason`.
    MonitorReason {
        SourceUnavailable => "followup_source_unavailable",
        ReviewerChanged => "monitored_reviewer_changed",
        MergeRequestClosed => "merge_request_closed",
        ApprovalConfirmed => "reviewer_approval_confirmed",
        ApprovalUnknown => "reviewer_approval_unknown",
        DiscussionUnavailable => "monitored_discussion_unavailable",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SelectedThread {
    pub original_note_id: ResourceId,
    pub discussion_id: Option<ResourceId>,
    pub reviewer_id: Option<ResourceId>,
    pub selected: bool,
    pub version: Option<ResourceId>,
    pub resolved: Option<bool>,
    pub finding_ids: Vec<ResourceId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Monitor {
    pub run_id: Option<RunId>,
    pub generation: Revision,
    pub state: MonitorState,
    pub policy_override: Option<bool>,
    pub binding_verified: bool,
    pub reason: Option<String>,
    pub updated_at: Timestamp,
    pub selections: Vec<SelectedThread>,
}

labelled!(
    BatchState {
        Pending => "pending",
        Reserved => "reserved",
        Executing => "executing",
        Completed => "completed",
        Cancelled => "cancelled",
        Reconciliation => "reconciliation",
    }
);

impl BatchState {
    /// The states that hold the review's one active batch.
    pub const ACTIVE: &'static [Self] = &[Self::Reserved, Self::Executing];
}

labelled!(
    /// Why a batch waits or ended; the API carries it as the batch's `hold_reason`. The last
    /// three are sentences an earlier ReviewQ stored on cancelled batches, read and never written.
    HoldReason {
        SourceUnavailable => "followup_source_unavailable",
        MergeRequestUnavailable => "followup_merge_request_unavailable",
        ReviewerChanged => "monitored_reviewer_changed",
        ApprovalConfirmed => "reviewer_approval_confirmed",
        ApprovalUnknown => "reviewer_approval_unknown",
        SelectedDiscussionUnavailable => "followup_selected_discussion_unavailable",
        PromptTooLarge => "followup_prompt_too_large",
        AgentUnavailable => "native_provider_unavailable",
        SessionNotLoaded => "native_session_not_loaded",
        WorkActive => "native_work_active",
        InputRequired => "native_input_required",
        SettingsUnproved => "native_settings_unproved",
        PresenceUnavailable => "native_companion_unavailable",
        IdleOnlyDeliveryUnavailable => "native_idle_only_delivery_unavailable",
        FollowupInputRequired => "followup_native_input_required",
        DeliveryUncertain => "followup_delivery_uncertain",
        DeliveryRejected => "followup_native_delivery_rejected",
        MergeRequestClosed => "merge_request_closed",
        MonitorReconfigured => "monitor_reconfigured",
        RetainedResultRequiresReconciliation => "Retained result requires reconciliation",
        EndedFollowupRetained => "Ended follow-up retained; automatic monitoring is no longer eligible",
        MrClosed => "MR closed",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Batch {
    pub batch_id: ResourceId,
    pub run_id: Option<RunId>,
    pub generation: Revision,
    pub state: BatchState,
    pub member_count: SafeCount,
    pub authority_verified: bool,
    pub checked_sha: Option<GitSha>,
    pub target_sha: Option<GitSha>,
    pub submission_id: Option<SubmissionId>,
    pub hold_reason: Option<String>,
    pub due_at: Option<Timestamp>,
    pub first_observed_at: Timestamp,
    pub latest_observed_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

labelled!(
    ResultKind {
        Final => "final",
        Unchanged => "unchanged",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ResultSummary {
    pub batch_id: ResourceId,
    pub run_id: RunId,
    pub receipt_id: Option<ResourceId>,
    pub kind: ResultKind,
    pub checked_sha: Option<GitSha>,
    pub completed_at: Timestamp,
    pub concern_count: SafeCount,
    #[schemars(length(max = 12))]
    pub finding_ids: Vec<ResourceId>,
    pub more_finding_ids: bool,
    pub reason_preview: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Enrollment {
    pub preferences: FollowupPreferences,
    pub monitor: Option<Monitor>,
    pub batches: Vec<Batch>,
    pub latest_completed_result: Option<ResultSummary>,
    pub unviewed_batch_count: SafeCount,
}

labelled!(
    NextAction {
        Review => "review",
        WaitingAuthor => "waiting_author",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FollowupAssessment {
    pub batch_id: ResourceId,
    pub receipt_id: Option<ResourceId>,
    pub discussion_id: ResourceId,
    pub conclusion: FindingConclusion,
    pub reason: String,
    pub next_action: NextAction,
    pub finding_ids: Vec<ResourceId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct AssessmentPage<I = FollowupAssessment> {
    #[schemars(length(max = 500))]
    pub items: Vec<I>,
    pub next_cursor: Option<PageCursor>,
    pub through_batch_id: Option<ResourceId>,
}

pub type ResultsResponse = Success<Page<ResultSummary>>;
pub type AssessmentsResponse<I = FollowupAssessment> = Success<AssessmentPage<I>>;

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct PreferencesRequest {
    pub submission_id: SubmissionId,
    pub expected_revision: Revision,
    pub automatic: Option<bool>,
    #[schemars(range(min = 1, max = 8))]
    pub auto_review_concurrency: Option<u8>,
}

labelled!(
    EnrollmentState {
        Enabled => "enabled",
        Paused => "paused",
    }
);

#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Selection {
    pub discussion_id: ResourceId,
    pub original_note_ids: Vec<UpstreamIdDto>,
    #[serde(default)]
    pub finding_ids: Vec<ResourceId>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ConfigureRequest {
    pub submission_id: SubmissionId,
    pub expected_generation: Option<Revision>,
    pub run_id: RunId,
    pub state: EnrollmentState,
    pub threads: Vec<Selection>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct MonitorRequest {
    pub submission_id: SubmissionId,
    pub expected_generation: Option<Revision>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MonitorReceipt {
    pub review_id: ReviewId,
    pub submission_id: SubmissionId,
    pub generation: Revision,
    pub state: MonitorState,
    pub batch_id: Option<ResourceId>,
}
