//! Inbox occurrence and exact assignment API.

use serde::{Deserialize, Serialize};

use crate::ids::numbers::SafeCount;
use crate::ids::provider::MergeRequestIid;
use crate::ids::{ProviderId, ResourceId, ReviewId, RunId, SessionKey, TicketKey};
use crate::labelled;
use crate::reply::Page;
use crate::timestamp::Timestamp;

pub mod desktop;

/// The most notifications one change may select: the browser's change and one piece of the
/// command line's `ack`.
pub const MAX_INBOX_SELECTION: usize = 2000;

labelled!(
    InboxView {
        Unread => "unread",
        All => "all",
    }
);

labelled!(
    NotificationAction {
        Read => "read",
        Unread => "unread",
        Dismiss => "dismiss",
    }
);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct StateRequest {
    pub action: NotificationAction,
    pub ids: Vec<ResourceId>,
}

labelled!(
    Tab {
        Changes => "changes",
        Agent => "agent",
        Findings => "findings",
        Overview => "overview",
    }
);

labelled!(
    /// Where a notification comes from. A notification from Git hosting or an agent also names
    /// its provider.
    NotificationSource {
        GitHosting => "git_hosting",
        Agent => "agent",
        Report => "report",
        Action => "action",
        Followup => "followup",
        Service => "service",
    }
);

labelled!(
    /// What a notification tells.
    NotificationKind {
        Reply => "reply",
        EditedReply => "edited_reply",
        Resolved => "resolved",
        Reopened => "reopened",
        NewHead => "new_head",
        ApprovalWithdrawn => "approval_withdrawn",
        AgentQuestion => "agent_question",
        AgentPermission => "agent_permission",
        AgentFailure => "agent_failure",
        Quota => "quota",
        ReportReady => "report_ready",
        ReportFailed => "report_failed",
        ActionNeedsInput => "action_needs_input",
        FollowupReady => "followup_ready",
        FollowupNeedsInput => "followup_needs_input",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Notification {
    pub id: ResourceId,
    pub source: NotificationSource,
    /// The Git hosting provider or the agent, for those two sources only.
    pub provider: Option<ProviderId>,
    pub kind: NotificationKind,
    pub review_id: ReviewId,
    pub run_id: Option<RunId>,
    pub session_key: Option<SessionKey>,
    pub label: String,
    pub event_ref: Option<ResourceId>,
    pub occurred_at: Timestamp,
    pub read_at: Option<Timestamp>,
    pub notified_at: Option<Timestamp>,
    pub desktop_status: Option<String>,
    pub desktop_reason: Option<String>,
    pub tab: Tab,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct UnreadCounts {
    pub unread_event_count: SafeCount,
    pub unread_mr_count: SafeCount,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct NotificationPage {
    #[serde(flatten)]
    pub page: Page<Notification>,
    #[serde(flatten)]
    pub counts: UnreadCounts,
    #[schemars(length(max = 100))]
    pub review_contexts: Vec<ReviewContext>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct NotificationDetail {
    pub item: Notification,
    pub review_context: ReviewContext,
    pub dismissed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReviewContext {
    pub review_id: ReviewId,
    pub title: String,
    pub ticket_title: Option<String>,
    pub project_path: String,
    pub iid: MergeRequestIid,
    #[schemars(length(max = 16))]
    pub ticket_keys: Vec<TicketKey>,
    pub our_comments: SafeCount,
    pub unread_replies: SafeCount,
    pub personal_approval: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct StateResult {
    pub affected_ids: Vec<ResourceId>,
    #[serde(flatten)]
    pub counts: UnreadCounts,
}

impl Default for InboxView {
    /// The inbox query reads unread notifications when it names no view.
    fn default() -> Self {
        Self::Unread
    }
}
