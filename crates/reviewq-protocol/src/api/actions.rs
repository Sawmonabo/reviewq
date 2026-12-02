//! Guarded publication state and exact targets.

use serde::Serialize;

use crate::ids::numbers::Revision;
use crate::ids::{
    GitSha, ReportHash, ResourceId, RunId, SessionKey, SubmissionId, TranscriptItemId, TurnId,
};
use crate::labelled;
use crate::timestamp::Timestamp;
use crate::tools::action::Declaration;

labelled!(
    Intent {
        Comments => "comments",
        Approval => "approval",
        Both => "both",
        Cancel => "cancel",
    }
);

labelled!(
    ActionState {
        Working => "working",
        Checking => "checking",
        Completed => "completed",
        RetryWait => "retry_wait",
        NeedsInput => "needs_input",
        Cancelled => "cancelled",
    }
);

labelled!(
    Evidence {
        Unknown => "unknown",
        Absent => "absent",
        Confirmed => "confirmed",
    }
);

labelled!(
    Approval {
        NotRequested => "not_requested",
        Unknown => "unknown",
        Absent => "absent",
        Confirmed => "confirmed",
    }
);

labelled!(
    /// Why an action waits, needs input or ended; the API carries it as the action's `reason`.
    ActionReason {
        NewDeclaration => "new_native_declaration",
        NewInput => "new_native_input",
        PublicationWorkActive => "publication_native_work_active",
        PublicationDeliveryRejected => "publication_delivery_rejected",
        PublicationDeliveryUncertain => "publication_delivery_uncertain",
        PublicationHeadOrScopeChanged => "publication_head_or_scope_changed",
        PublicationOutcomeUnconfirmed => "publication_outcome_unconfirmed",
        PublicationEvidenceUnavailable => "publication_evidence_unavailable",
        PublicationReviewerChanged => "publication_reviewer_changed",
    }
);

impl ActionState {
    /// The states an action is still checked in.
    pub const OPEN: &'static [Self] = &[
        Self::Working,
        Self::Checking,
        Self::RetryWait,
        Self::NeedsInput,
    ];
    /// The states an action never leaves.
    pub const FINAL: &'static [Self] = &[Self::Completed, Self::Cancelled];
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Target {
    pub body_sha256: ReportHash,
    pub discussion_id: Option<ResourceId>,
    pub evidence: Evidence,
    pub note_id: Option<ResourceId>,
    pub observed_at: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PublicationAction {
    pub action_id: ResourceId,
    pub run_id: RunId,
    pub request_entry_id: Option<TranscriptItemId>,
    pub turn_id: Option<TurnId>,
    pub call_id: Option<ResourceId>,
    pub reviewed_sha: Option<GitSha>,
    pub revision: Revision,
    pub intent: Intent,
    pub state: ActionState,
    pub targets: Vec<Target>,
    pub approval: Approval,
    pub approval_observed_at: Option<Timestamp>,
    pub checked_at: Option<Timestamp>,
    pub attempts: u8,
    pub pending_submission_id: Option<SubmissionId>,
    pub last_executed_submission_id: Option<SubmissionId>,
    pub last_executed_turn_id: Option<TurnId>,
    pub next_check_at: Option<Timestamp>,
    pub reason: Option<String>,
}

#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclareCommand {
    pub session_key: SessionKey,
    pub call_id: ResourceId,
    pub turn_id: Option<TurnId>,
    pub request_entry_id: Option<TranscriptItemId>,
    pub declaration: Declaration,
}

#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileCommand {
    pub session_key: SessionKey,
    pub call_id: ResourceId,
}
