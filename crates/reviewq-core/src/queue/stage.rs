//! Visible workflow classification over observed facts, and the SQL functions the queue's
//! views call.

use reviewq_protocol::api::queue::{RunStage, StageReason};
use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stage {
    pub stage: RunStage,
    pub reason: StageReason,
}

struct WorkspaceEvidence<'a> {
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

/// The queue's SQL functions: the stage classifier and the queue state.
pub(crate) fn sql_functions(db: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    db.create_scalar_function("reviewq_stage", 19, flags, |args| {
        let newest: Option<String> = args.get(2)?;
        let action: Option<String> = args.get(7)?;
        let intent: Option<String> = args.get(8)?;
        let followup: Option<String> = args.get(10)?;
        let decision: Option<String> = args.get(16)?;
        let recovery: Option<String> = args.get(18)?;
        let stage = classify_review(&WorkspaceEvidence {
            open: args.get(0)?,
            registered: args.get(1)?,
            newest_activity: newest.as_deref(),
            blocking_question: args.get(3)?,
            any_question: args.get(4)?,
            family_working: args.get(5)?,
            family_failed: args.get(6)?,
            action: action.as_deref(),
            action_intent: intent.as_deref(),
            report_failed: args.get(9)?,
            followup_state: followup.as_deref(),
            uncertain_delivery: args.get(11)?,
            personal_approval: args.get(12)?,
            approval_withdrawn: args.get(13)?,
            pending_source: args.get(14)?,
            pending_report: args.get(15)?,
            decision: decision.as_deref(),
            reviewer_comments: args.get(17)?,
            recovery: recovery.as_deref(),
        });
        Ok(stage.map(|stage| format!("{}/{}", stage.stage, stage.reason)))
    })?;
    db.create_scalar_function("reviewq_fold", 1, flags, |args| {
        Ok(args.get::<String>(0)?.to_lowercase())
    })?;
    db.create_scalar_function("reviewq_queue_state", 6, flags, |args| {
        let decision: Option<String> = args.get(4)?;
        Ok(queue_state(
            args.get(0)?,
            args.get(1)?,
            args.get(2)?,
            args.get(3)?,
            decision.as_deref(),
            args.get(5)?,
        ))
    })
}

fn classify_review(evidence: &WorkspaceEvidence<'_>) -> Option<Stage> {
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

fn queue_state(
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
