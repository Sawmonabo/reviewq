//! Visible workflow classification over observed facts.

use reviewq_protocol::api::queue::{RunStage, StageReason};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stage {
    pub stage: RunStage,
    pub reason: StageReason,
}

pub struct WorkspaceEvidence<'a> {
    pub open: bool,
    pub registered: bool,
    pub newest_activity: Option<&'a str>,
    pub blocking_question: bool,
    pub any_question: bool,
    pub family_working: bool,
    pub family_failed: bool,
    pub action: Option<&'a str>,
    pub action_intent: Option<&'a str>,
    pub report_failed: bool,
    pub followup_state: Option<&'a str>,
    pub uncertain_delivery: bool,
    pub personal_approval: Option<bool>,
    pub approval_withdrawn: bool,
    pub pending_source: bool,
    pub pending_report: bool,
    pub decision: Option<&'a str>,
    pub reviewer_comments: bool,
    pub recovery: Option<&'a str>,
}

pub fn classify_review(evidence: &WorkspaceEvidence<'_>) -> Option<Stage> {
    use RunStage::{Archived, NeedsInput, Waiting, Working};
    use StageReason as Reason;
    if !evidence.registered {
        return None;
    }
    let (stage, reason) = match evidence {
        e if !e.open => (Archived, Reason::ClosedMr),
        e if e.blocking_question => (NeedsInput, Reason::AgentInput),
        e if e.newest_activity == Some("blocked") => (NeedsInput, Reason::PermissionRequired),
        e if e.newest_activity == Some("working") => (Working, Reason::LeadWorking),
        e if e.family_failed && !e.pending_report && e.recovery.is_none() => {
            (NeedsInput, Reason::AgentFailed)
        }
        e if e.family_working => (Working, Reason::SessionWorking),
        e if e.any_question => (NeedsInput, Reason::AgentInput),
        e if matches!(e.action, Some("working" | "checking")) => (Working, Reason::ActionVerifying),
        e if e.report_failed => (NeedsInput, Reason::ReportFailed),
        e if matches!(e.recovery, Some("waiting" | "queued")) => (Waiting, Reason::RecoveryPending),
        e if matches!(e.recovery, Some("disabled" | "cancelled")) => {
            (NeedsInput, Reason::RecoveryRequired)
        }
        e if e.recovery == Some("uncertain") => (NeedsInput, Reason::RecoveryUncertain),
        e if e.uncertain_delivery || e.followup_state == Some("reconciliation") => {
            (NeedsInput, Reason::DeliveryUncertain)
        }
        e if e.action == Some("retry_wait") => (Waiting, Reason::ActionRetry),
        e if e.action == Some("needs_input") => (NeedsInput, Reason::ActionNeedsInput),
        e if e.approval_withdrawn && e.personal_approval != Some(true) => {
            (NeedsInput, Reason::ApprovalWithdrawn)
        }
        e if matches!(e.followup_state, Some("pending" | "reserved"))
            && e.personal_approval != Some(true) =>
        {
            (Waiting, Reason::FollowupPending)
        }
        e if e.followup_state == Some("executing") => (Working, Reason::FollowupWorking),
        e if e.followup_state == Some("ready") && e.personal_approval != Some(true) => {
            (NeedsInput, Reason::FollowupReady)
        }
        e if e.pending_source && e.personal_approval != Some(true) => {
            (NeedsInput, Reason::DiscussionUpdate)
        }
        e if e.action == Some("completed") && e.action_intent == Some("comments") => {
            (Waiting, Reason::WaitingAuthor)
        }
        e if e.personal_approval == Some(true)
            || (e.action == Some("completed")
                && matches!(e.action_intent, Some("approval" | "both"))) =>
        {
            (Waiting, Reason::AwaitingMerge)
        }
        e if e.pending_report => (NeedsInput, Reason::ReportReady),
        e if e.decision == Some("reviewed") => (Waiting, Reason::AwaitingMerge),
        e if e.decision == Some("waiting_author") || e.reviewer_comments => {
            (Waiting, Reason::WaitingAuthor)
        }
        _ => (NeedsInput, Reason::DecisionRequired),
    };
    Some(Stage { stage, reason })
}

pub fn queue_state(
    open: bool,
    approved: Option<bool>,
    pending: bool,
    changed_after_handoff: bool,
    decision: Option<&str>,
    comments: bool,
) -> &'static str {
    if !open {
        "archive"
    } else if approved == Some(true) {
        "reviewed"
    } else if pending || changed_after_handoff {
        "followup"
    } else if decision == Some("reviewed") {
        "reviewed"
    } else if decision == Some("waiting_author") || comments {
        "waiting_author"
    } else {
        "needs_review"
    }
}
