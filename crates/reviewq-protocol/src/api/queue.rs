//! Compact queue and review projections.

use serde::{Deserialize, Serialize};

use crate::api::decisions::Attention;
use crate::api::decisions::DecisionView;
use crate::api::decisions::Disposition;
use crate::api::reports::Coverage;
use crate::api::settings::ConnectionsState;
use crate::ids::ProviderId;
use crate::ids::numbers::EventCursor;
use crate::ids::numbers::{Revision, SafeCount};
use crate::ids::provider::{BoardId, MergeRequestIid, ProjectId, SprintId, UserId};
use crate::ids::{CheckpointId, GitSha, PageCursor, ReviewId, RunId, SessionKey, TicketKey};
use crate::labelled;
use crate::reply::{ErrorBody, Page, Success};
use crate::timestamp::Timestamp;

pub mod archive;
pub mod runs;
pub mod sprints;
pub mod tracking;

labelled!(
    /// The `state` of an answer whose ticket lookup has not finished.
    LookupState {
        Unfinished => "unfinished",
    }
);

labelled!(
    ArchiveDate {
        Decision => "decision",
        Report => "report",
        Followup => "followup",
    }
);

labelled!(
    ArchiveMembership {
        Verified => "verified",
        Partial => "partial",
        Unknown => "unknown",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct QueuePage {
    #[serde(flatten)]
    pub page: Page<QueueRow>,
    pub total_rows: SafeCount,
    pub total_mrs: SafeCount,
    pub facets: QueueFacets,
    pub sync: QueueSync,
    pub settings_revision: Revision,
}

pub type QueuePageResponse = Success<QueuePage>;

labelled!(
    /// Which sprints the queue page lists: the query's `sprint`.
    SprintMode {
        Active => "active",
        Any => "any",
        None => "none",
        Selected => "selected",
    }
);

labelled!(
    /// Whose merge requests the queue page lists: the query's `ownership`.
    Ownership {
        Others => "others",
        Mine => "mine",
        All => "all",
    }
);

labelled!(
    /// Which merge requests of the queue the page lists: the query's `state`.
    QueuePhase {
        AllOpen => "all_open",
        NeedsReview => "needs_review",
        Followup => "followup",
        WaitingAuthor => "waiting_author",
        Reviewed => "reviewed",
        Archive => "archive",
    }
);

labelled!(
    /// How the queue page is ordered: the query's `sort`.
    QueueOrder {
        Recent => "recent",
        Oldest => "oldest",
        Author => "author",
        Ticket => "ticket",
    }
);

/// The queue page's query, as the route reads it from the address.
pub struct QueueRequest {
    /// `scope=none`: the page lists nothing the scope would.
    pub empty_scope: bool,
    pub board_ids: Vec<BoardId>,
    pub project_ids: Vec<ProjectId>,
    pub sprint: SprintMode,
    pub sprint_pairs: Vec<sprints::SprintPair>,
    pub ownership: Ownership,
    pub author_id: Option<UserId>,
    pub state: QueuePhase,
    pub hide_reviewed: bool,
    pub hide_in_progress: bool,
    /// The search text as the address gives it.
    pub q: String,
    pub sort: QueueOrder,
    pub limit: u16,
    pub cursor: Option<String>,
}

labelled!(
    RefreshState {
        Running => "running",
        Succeeded => "succeeded",
        Failed => "failed",
        Superseded => "superseded",
    }
);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RefreshReceipt {
    pub refresh_id: EventCursor,
    pub settings_revision: Revision,
    pub state: RefreshState,
    pub finished_at: Option<Timestamp>,
    pub total_rows: Option<SafeCount>,
    pub error: Option<ErrorBody>,
}

pub type RefreshResponse = Success<RefreshReceipt>;

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum QueueRow {
    Mr(Box<MergeRequestRow>),
    UnmatchedTicket(UnmatchedTicket),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MergeRequestRow {
    pub review_id: ReviewId,
    pub project_id: ProjectId,
    pub project_path: String,
    pub iid: MergeRequestIid,
    pub title: String,
    pub tickets: Vec<CompactTicket>,
    pub author: Option<Named<UserId>>,
    pub source_sha: GitSha,
    pub mr_state: MergeRequestState,
    pub queue_state: QueueStatus,
    pub updated_at: Timestamp,
    pub draft: bool,
    pub own: bool,
    pub our_comments: SafeCount,
    pub unread_replies: SafeCount,
    pub personal_approval: Option<bool>,
    pub registered_lead_count: SafeCount,
    pub run_stage: Option<RunStage>,
    pub reason_kind: Option<StageReason>,
    pub has_agent_questions: bool,
    pub focused_run_id: Option<RunId>,
    pub focus_session_key: Option<SessionKey>,
    pub focused_provider: Option<ProviderId>,
    pub focused_lead_name: Option<String>,
    pub focused_activity: Option<FocusedActivity>,
    pub registered_providers: Vec<ProviderId>,
    pub unread_non_reply_count: SafeCount,
    pub current_disposition: Option<Disposition>,
    pub focused_launch: Option<FocusedLaunch>,
    pub focused_report_reviewed_sha: Option<GitSha>,
    pub full_mr_reviewed_sha: Option<GitSha>,
    pub coverage: Option<Coverage>,
    pub last_activity_at: Option<Timestamp>,
}

labelled!(
    /// Most recent verified phase on the focused agent session.
    FocusedActivity {
        Idle => "idle",
        Working => "working",
        Blocked => "blocked",
        Failed => "failed",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FocusedLaunch {
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CompactTicket {
    pub key: TicketKey,
    pub title: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct UnmatchedTicket {
    pub key: TicketKey,
    pub title: String,
    pub status: String,
    pub priority: Option<String>,
    pub assignee: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct QueueFacets {
    pub boards: Vec<Named<BoardId>>,
    pub projects: Vec<Named<ProjectId>>,
    pub sprints: Vec<SprintFacet>,
    pub authors: Vec<Named<UserId>>,
    pub hide_reviewed: SafeCount,
    pub hide_in_progress: SafeCount,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[schemars(rename = "Named{Id}")]
pub struct Named<Id> {
    pub id: Id,
    pub label: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SprintFacet {
    pub board_id: BoardId,
    pub id: SprintId,
    pub label: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct QueueSync {
    pub mode: ConnectionsState,
    pub active: bool,
    pub stale: bool,
    pub last_attempt_at: Option<Timestamp>,
    pub last_success_at: Option<Timestamp>,
    pub error: Option<ErrorBody>,
}

labelled!(
    MergeRequestState {
        Open => "open",
        Closed => "closed",
        Merged => "merged",
    }
);

labelled!(
    QueueStatus {
        NeedsReview => "needs_review",
        WaitingAuthor => "waiting_author",
        Followup => "followup",
        Reviewed => "reviewed",
        Archive => "archive",
    }
);

labelled!(
    RunStage {
        NeedsInput => "needs_input",
        Working => "working",
        Waiting => "waiting",
        Archived => "archived",
    }
);

labelled!(
    /// Why a review sits in its stage, from the stage classifier.
    StageReason {
        ClosedMr => "closed_mr",
        AgentInput => "agent_input",
        PermissionRequired => "permission_required",
        LeadWorking => "lead_working",
        AgentFailed => "agent_failed",
        SessionWorking => "session_working",
        ActionVerifying => "action_verifying",
        ReportFailed => "report_failed",
        RecoveryPending => "recovery_pending",
        RecoveryRequired => "recovery_required",
        ActionRetry => "action_retry",
        ActionNeedsInput => "action_needs_input",
        ApprovalWithdrawn => "approval_withdrawn",
        FollowupPending => "followup_pending",
        FollowupWorking => "followup_working",
        FollowupReady => "followup_ready",
        DiscussionUpdate => "discussion_update",
        WaitingAuthor => "waiting_author",
        AwaitingMerge => "awaiting_merge",
        ReportReady => "report_ready",
        DecisionRequired => "decision_required",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReviewOverview {
    pub review: MergeRequestRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub our_discussions: Option<DiscussionCounts>,
    pub web_url: String,
    pub decision_revision: Revision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention: Option<Attention>,
    pub settings_revision: Revision,
    pub checkpoint_id: Option<CheckpointId>,
    pub runs: Page<RunSummary>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DiscussionCounts {
    pub total: SafeCount,
    pub open: Option<SafeCount>,
}

pub type ReviewOverviewResponse = Success<ReviewOverview>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RunSummary {
    pub run_id: RunId,
    pub lead_session_key: SessionKey,
    pub provider: ProviderId,
    pub lead_name: Option<String>,
    pub started_at: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
#[derive(schemars::JsonSchema)]
pub enum ReviewSelection {
    WithLead {
        review_id: ReviewId,
        run_id: RunId,
        lead_session_key: SessionKey,
    },
    WithoutLead {
        review_id: ReviewId,
        run_id: (),
        lead_session_key: (),
    },
}

pub type ReviewSelectionResponse = Success<ReviewSelection>;

/// A ticket lookup that has not finished: the sentence that says so, and the cursor the same
/// request goes on from when it is sent again with it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnfinishedLookup {
    pub state: LookupState,
    pub message: String,
    pub cursor: PageCursor,
}
