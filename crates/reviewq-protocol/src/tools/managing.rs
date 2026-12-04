//! The eight management tools' inputs, and the size of a call and of its result. ReviewQ
//! serves them on the MCP server, and over an agent plugin's bridge for an agent that has one.

use serde::{Deserialize, Serialize};

use crate::api::followups::EnrollmentState;
use crate::api::followups::Selection;
use crate::api::launch::Invocation;
use crate::api::reports::FeedbackReference;
use crate::api::reports::FindingKind;
use crate::api::sessions::questions::Values;
use crate::api::transcripts::Direction;
use crate::ids::PageCursor;
use crate::ids::ProviderId;
use crate::ids::numbers::Revision;
use crate::ids::numbers::SafeCount;
use crate::ids::{GitSha, ResourceId, RunId, SessionKey, SubmissionId, TranscriptItemId};
use crate::message_text::MessageText;

/// Largest request a management call arrives in: the MCP request body, or the bridge route's
/// body. It is meant to exceed the arguments a model writes in one tool call, so every input a
/// model sends reaches the handler and gets the handler's own refusal.
pub const MAX_MANAGEMENT_REQUEST_BYTES: usize = 1024 * 1024;

/// Largest result of one management call, as the MCP server encodes it: the result's JSON as
/// the text of a tool result. Each handler that returns a page shortens it until it fits, so a
/// result is never cut. The bridge route answers the same JSON unescaped in its reply
/// envelope, which stays within this bound plus the envelope.
pub const MAX_MANAGEMENT_RESULT_BYTES: usize = 512 * 1024;

/// One management call an agent plugin's bridge posts to `/api/v1/tools/managing`: the tool's
/// name, as `Tool::name` gives it, and its input object.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManageRequest {
    pub tool: String,
    pub input: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SearchReviews {
    /// Text to look for; empty or absent searches nothing and lists by filter alone.
    #[schemars(length(max = 200))]
    pub query: Option<String>,
    pub filter: Option<ReviewFilter>,
    pub offset: Option<u32>,
    pub limit: Option<u16>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum ReviewFilter {
    All,
    Unstarted,
    Working,
    Waiting,
    NeedsInput,
    AgentQuestions,
    Archived,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct GetReview {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub offset: Option<u32>,
    pub limit: Option<u16>,
    pub launch_submission_id: Option<SubmissionId>,
    pub message_submission_id: Option<SubmissionId>,
    pub session_cursor: Option<PageCursor>,
    pub session_limit: Option<u16>,
    pub question_id: Option<ResourceId>,
    pub report: Option<ReportRead>,
}

#[derive(Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
#[derive(schemars::JsonSchema)]
pub enum ReportRead {
    Summary {
        receipt_id: Option<ResourceId>,
    },
    Section {
        receipt_id: Option<ResourceId>,
        offset: Option<SafeCount>,
        characters: Option<u32>,
    },
    Versions {
        cursor: Option<String>,
        limit: Option<u16>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct GetFindings {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub receipt_id: Option<ResourceId>,
    pub state: Option<FindingState>,
    pub kind: Option<FindingKind>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

/// Which findings of a published version a read returns. A version shows its open findings
/// and records the outcome that retired each finding it closed; it holds nothing about a
/// finding retired by an earlier version.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum FindingState {
    Open,
    Retired,
    All,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ReadAgentTranscript {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub read: TranscriptRead,
}

#[derive(Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
#[derive(schemars::JsonSchema)]
pub enum TranscriptRead {
    Page {
        cursor: Option<String>,
        limit: Option<u16>,
        direction: Option<Direction>,
        around_id: Option<TranscriptItemId>,
        locator: Option<String>,
    },
    Content {
        #[serde(rename = "ref")]
        reference: String,
        cursor: Option<String>,
    },
    Search {
        query: String,
        cursor: Option<String>,
        direction: Option<Direction>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SendAgentMessage {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub submission_id: SubmissionId,
    pub text: MessageText,
    pub finding: Option<FeedbackReference>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct StartReview {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub provider: ProviderId,
    pub submission_id: SubmissionId,
    pub expected_sha: Option<GitSha>,
    pub invocation: Option<Invocation>,
    pub context: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SetThreadFollowups {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub run_id: Option<RunId>,
    pub action: FollowupAction,
    pub submission_id: SubmissionId,
    pub expected_generation: Option<Revision>,
    pub threads: Option<Vec<Selection>>,
    pub state: Option<EnrollmentState>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum FollowupAction {
    Configure,
    Pause,
    Resume,
    ReviewNow,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct AnswerAgentQuestion {
    pub target: String,
    /// The cursor an answer whose state is unfinished gave: the same input with it goes on
    /// with the lookup of target. It is not part of the input a submissionId names.
    #[serde(default, skip_serializing)]
    pub lookup_cursor: Option<PageCursor>,
    pub session_key: Option<SessionKey>,
    pub request_id: ResourceId,
    pub submission_id: SubmissionId,
    pub answers: std::collections::BTreeMap<String, Values>,
}
