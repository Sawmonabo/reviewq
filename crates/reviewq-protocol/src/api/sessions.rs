//! Run detail, session rows, registration, terminal hand-off and send, with the value lists
//! of messages, recovery and questions.

use serde::{Deserialize, Serialize};

use crate::api::launch::RequestEvidence;
use crate::api::launch::RunLaunchDetails;
use crate::ids::ProviderId;
use crate::ids::ReportHash;
use crate::ids::ResourceId;
use crate::ids::{ReviewId, RunId, SessionKey, SubmissionId, TranscriptItemId, TurnId};
use crate::labelled;
use crate::message_text::MessageText;
use crate::reply::{Page, Success};
use crate::timestamp::Timestamp;

pub mod messages;
pub mod questions;
pub mod recovery;

labelled!(
    RecordedPurpose {
        User => "user",
        ReportFeedback => "report_feedback",
        Recovery => "recovery",
        ThreadFollowup => "thread_followup",
        Publication => "publication",
    }
);

labelled!(
    DeliveryState {
        Queued => "queued",
        Dispatching => "dispatching",
        Started => "started",
        Rejected => "rejected",
    }
);

impl DeliveryState {
    /// The states of a message still on its way: it is sent, or read back until its agent's
    /// record shows it or its end comes.
    pub const PENDING: &'static [Self] = &[Self::Queued, Self::Dispatching];
}

labelled!(
    QuestionState {
        Pending => "pending",
        Submitting => "submitting",
        Answered => "answered",
        Closed => "closed",
        Unavailable => "unavailable",
        Uncertain => "uncertain",
    }
);

impl QuestionState {
    /// Whether an answer attempt in this state may still settle: it was sent, or its outcome
    /// is unknown.
    pub fn can_settle(self) -> bool {
        matches!(self, Self::Submitting | Self::Uncertain)
    }
}

labelled!(
    QuestionMode {
        Agent => "agent",
        Async => "async",
    }
);

labelled!(
    Kind {
        UsageLimit => "usage_limit",
        ModelCapacity => "model_capacity",
        Access => "access",
    }
);

labelled!(
    RecoveryState {
        Disabled => "disabled",
        Waiting => "waiting",
        Queued => "queued",
        Started => "started",
        Cancelled => "cancelled",
        Complete => "complete",
    }
);

impl RecoveryState {
    /// The states of an episode still at work on its run, which keep the run from settling.
    pub const BUSY: &'static [Self] = &[Self::Waiting, Self::Queued, Self::Started];
}

labelled!(
    InterruptOutcome {
        Interrupted => "interrupted",
        Deferred => "deferred",
        Rejected => "rejected",
        Uncertain => "uncertain",
    }
);

/// The browser body for POST /runs/{runId}/sessions/{sessionKey}/messages.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SendMessageRequest {
    pub submission_id: SubmissionId,
    pub text: MessageText,
}

/// The addressed receipt for the message send and receipt lookup routes.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DeliveryReceipt {
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub session_key: SessionKey,
    #[serde(flatten)]
    pub state: DeliveryReceiptState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_ref: Option<DeliveryReportRef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DeliveryReportRef {
    pub receipt_id: ResourceId,
    pub report_hash: ReportHash,
    pub current_receipt_id: Option<ResourceId>,
}

/// The snapshot returned by message send and receipt lookup.
pub type DeliveryReceiptResponse = Success<DeliveryReceipt>;

/// The known durable state of one message submission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum DeliveryReceiptState {
    Queued { observed_input: () },
    Dispatching { observed_input: () },
    Started { observed_input: ObservedInputDto },
    Rejected { observed_input: () },
}

/// The agent input confirmed for this submission within the addressed run/session. An agent
/// whose reply named the turn, on a version whose record carries no input ID, gives no entry.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ObservedInputDto {
    pub turn_id: TurnId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<TranscriptItemId>,
}

/// Confirmed run detail, with the exact lead and bounded safe session summaries.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RunDetail {
    pub review_id: ReviewId,
    pub run_id: RunId,
    pub lead_session_key: SessionKey,
    pub lead_agent_session_id: ResourceId,
    pub lead_cwd: String,
    pub lead_metadata: SessionMetadata,
    pub sessions: Page<SessionSummary>,
    pub launch: Option<RunLaunchDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_evidence: Option<RequestEvidence>,
}

pub type RunDetailResponse = Success<RunDetail>;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SessionSummary {
    pub session_key: SessionKey,
    pub parent_session_key: Option<SessionKey>,
    pub provider: ProviderId,
    pub agent_session_id: ResourceId,
    pub cwd: String,
    pub metadata: SessionMetadata,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SessionMetadata {
    pub name: Option<String>,
    pub status: Option<String>,
    pub started_at: Option<Timestamp>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TerminalResult {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub provider: ProviderId,
    pub agent_session_id: ResourceId,
    #[serde(flatten)]
    pub handoff: TerminalHandoff,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum TerminalHandoff {
    Command { command: String, opened: bool },
    RestoreCheckout,
    ConfigureProvider,
    ForegroundAgent,
    InspectParent,
}

pub type TerminalResponse = Success<TerminalResult>;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct RegisterSessionRequest {
    pub review_id: ReviewId,
    pub provider: ProviderId,
    pub agent_session_id: ResourceId,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RegisteredSession {
    pub review_id: ReviewId,
    pub run_id: RunId,
    pub lead_session_key: SessionKey,
    pub provider: ProviderId,
    pub agent_session_id: ResourceId,
    pub cwd: String,
    pub review_checkout: Option<String>,
}

pub type RegisteredSessionResponse = Success<RegisteredSession>;
