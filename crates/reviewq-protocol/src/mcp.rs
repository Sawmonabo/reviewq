//! The management tools ReviewQ serves to agent hosts, on the MCP server for Codex and over
//! the plugin's bridge for Claude: their names, descriptions, input schemas, and the size of a
//! call and of its result.

use serde::{Deserialize, Serialize};

use crate::{
    GitShaDto, HistoryEntryIdDto, HostProviderDto, MessageTextDto, ResourceIdDto, RevisionDto,
    RunIdDto, SessionKeyDto, SubmissionIdDto,
};

/// What the model reads when a Claude session calls one of the plugin's ReviewQ tools by a
/// name ReviewQ does not serve, as a session still running an older plugin does after an
/// update.
pub const UNKNOWN_TOOL_CLAUDE: &str = "This ReviewQ tool is not available; ask the user to run /reload-plugins to load the current ReviewQ tools.";

/// Largest request a management call arrives in: the MCP request body, or the bridge route's
/// body. It is meant to exceed the arguments a model writes in one tool call, so every input a
/// model sends reaches the handler and gets the handler's own refusal.
pub const MAX_MANAGEMENT_REQUEST_BYTES: usize = 1024 * 1024;

/// Largest result of one management call, as the MCP server encodes it: the result's JSON as
/// the text of a tool result. Each handler that returns a page shortens it until it fits, so a
/// result is never cut. The bridge route answers the same JSON unescaped in its reply
/// envelope, which stays within this bound plus the envelope.
pub const MAX_MANAGEMENT_RESULT_BYTES: usize = 512 * 1024;

/// One management call the Claude plugin's bridge posts to `/api/v1/native/manage`: the tool's
/// name, as `ManagementTool::name` gives it, and its input object.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManageRequest {
    pub tool: String,
    pub input: serde_json::Map<String, serde_json::Value>,
}

/// What the model reads when a Codex session calls a ReviewQ tool by a name ReviewQ does not
/// serve, as one still holding an older tool list does after an update.
pub const UNKNOWN_TOOL_CODEX: &str = "This ReviewQ tool is not available; ask the user to restart this Codex session to load the current ReviewQ tools.";

/// One management tool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ManagementTool {
    SearchReviews,
    GetReview,
    GetFindings,
    ReadAgentTranscript,
    SendAgentMessage,
    StartReview,
    AnswerAgentQuestion,
    SetThreadFollowups,
}

/// Every management tool, in the order the MCP server lists them.
pub const MANAGEMENT_TOOLS: [ManagementTool; 8] = [
    ManagementTool::SearchReviews,
    ManagementTool::GetReview,
    ManagementTool::GetFindings,
    ManagementTool::ReadAgentTranscript,
    ManagementTool::SendAgentMessage,
    ManagementTool::StartReview,
    ManagementTool::AnswerAgentQuestion,
    ManagementTool::SetThreadFollowups,
];

impl ManagementTool {
    /// The tool name the MCP server lists.
    pub const fn name(self) -> &'static str {
        match self {
            Self::SearchReviews => "search_reviews",
            Self::GetReview => "get_review",
            Self::GetFindings => "get_findings",
            Self::ReadAgentTranscript => "read_agent_transcript",
            Self::SendAgentMessage => "send_agent_message",
            Self::StartReview => "start_review",
            Self::AnswerAgentQuestion => "answer_agent_question",
            Self::SetThreadFollowups => "set_thread_followups",
        }
    }

    /// The description the model reads.
    pub const fn description(self) -> &'static str {
        match self {
            Self::SearchReviews => {
                "Finds reviews of every project configured in ReviewQ by text and status, a page at a time. query matches what the dashboard's search matches (merge request title, project path, author, ticket key and title) and the titles of the findings any published report version of the review showed; a review found by a finding title names that finding as matchedFinding, with its run's sessionKey and the receiptId of the newest version that showed it, ready for get_findings. filter picks all, unstarted, working, waiting, needs_input, agent_questions or archived, and both apply; it defaults to all with a query and to needs_input without one. offset and limit page through the list. Returns each review's summary and dashboard link, the total, nextOffset and when ReviewQ last synced the projects."
            }
            Self::GetReview => {
                "Opens one review, named in target by its ticket, merge request or registration: its reviewing agents' runs, paged with offset and limit, its follow-ups and dashboard links. For the lead agent's run, or the run of the session sessionKey names, it also returns the agent's pending questions, its posting action, sessions and recovery, the delivery of the last message or of the one messageSubmissionId names, and one read of the run's published report chosen by report: summary, the default, gives a version's summary; versions lists the run's published versions newest first, each with its receiptId, publication time, verdict, reviewed commit and parent version, paged by cursor and limit; section gives a version's text from offset. summary and section read the current version unless receiptId names an older one. launchSubmissionId reads what became of a start_review call."
            }
            Self::GetFindings => {
                "Reads the findings of one published report version of a review named in target: the lead agent's run, or the run of the session sessionKey names, at its current version or the older one receiptId names. state picks open findings, the ones the version shows, retired findings, the ones the version closed with an outcome such as fixed, or all, the default; kind picks functional or quality findings. Returns the version and its findings in ID order, each with its title, severity, blocking, kind, state, outcome, locations, issue, consequence, evidence, proposed comment and the GitLab note that comment replies to. Follow nextCursor with the same arguments for the rest. Only published versions are read: for a run with none, report is null and findings is empty."
            }
            Self::ReadAgentTranscript => {
                "Reads a reviewing agent's transcript a bounded page at a time, the lead's or the one sessionKey names. read.kind page reads entries from a cursor, direction or aroundId; search finds the entries whose text contains query, oldest first or, with direction older, newest first, and returns each match's entryId with the text around it, which a page read with that entry as aroundId shows in place; content reads one long entry by the ref a page returned. Follow the returned continuation for more."
            }
            Self::SendAgentMessage => {
                "Queues a message for the review's lead agent, or the one sessionKey names, only when the user asked you to send it. Give the user's text; finding points the message at a finding or passage of a published report version. submissionId is a new random UUID, reused only to retry this same call. Returns the delivery receipt: queued is not yet delivered."
            }
            Self::StartReview => {
                "Starts a review of target with the provider the user chose, only when the user asked for it. invocation, context, model and effort choose how the agent starts. submissionId is a new random UUID, reused only to retry this same call. Returns the new run and its dashboard link, or the saved attempt while it is still starting. When other launches fill every slot, its launch is still starting near the call's time limit, or a repeat finds it already starting, it returns with a status saying so and the launch goes on by itself; check it with get_review and launchSubmissionId."
            }
            Self::AnswerAgentQuestion => {
                "Answers a question that a reviewing agent asked through its host's own question prompt: give that prompt's requestId and one answer per question. submissionId is a new random UUID, reused only to retry this same call. Only a Codex agent's prompt can be answered here; a Claude agent's question is answered in its terminal or in ReviewQ. A review paused with wait_for_user is not answered with this tool: send the agent a message with send_agent_message, or type the reply in its terminal."
            }
            Self::SetThreadFollowups => {
                "Sets which GitLab discussions of a review ReviewQ follows up on for its lead agent, or pauses, resumes or runs those follow-ups now, only when the user asked for it. configure takes the threads to follow and their state; give the expectedGeneration you last read. submissionId is a new random UUID, reused only to retry this same call. A follow-up check reassesses the threads privately and posts nothing."
            }
        }
    }

    /// Whether a call changes something, so a repeat must carry the same `submissionId`.
    pub const fn changes(self) -> bool {
        match self {
            Self::SearchReviews
            | Self::GetReview
            | Self::GetFindings
            | Self::ReadAgentTranscript => false,
            Self::SendAgentMessage
            | Self::StartReview
            | Self::AnswerAgentQuestion
            | Self::SetThreadFollowups => true,
        }
    }

    /// The tool the MCP server lists as `name`, if it is a management tool.
    pub fn from_name(name: &str) -> Option<Self> {
        MANAGEMENT_TOOLS
            .into_iter()
            .find(|tool| tool.name() == name)
    }

    /// The tool's input schema, the one both hosts register: the MCP server lists it, and the
    /// Claude plugin's generated module carries it.
    #[cfg(feature = "schema")]
    pub fn input_schema(self) -> serde_json::Map<String, serde_json::Value> {
        self.input_schema_in(schemars::generate::SchemaSettings::draft2020_12())
    }

    /// The tool's input schema in the draft `settings` name, as the call's input is read. The
    /// one place that names each tool's input type.
    #[cfg(feature = "schema")]
    pub fn input_schema_in(
        self,
        settings: schemars::generate::SchemaSettings,
    ) -> serde_json::Map<String, serde_json::Value> {
        fn root<T: schemars::JsonSchema>(
            settings: schemars::generate::SchemaSettings,
        ) -> schemars::Schema {
            let generator = settings.for_deserialize().into_generator();
            generator.into_root_schema_for::<T>()
        }
        let schema = match self {
            Self::SearchReviews => root::<SearchReviews>(settings),
            Self::GetReview => root::<GetReview>(settings),
            Self::GetFindings => root::<GetFindings>(settings),
            Self::ReadAgentTranscript => root::<ReadAgentTranscript>(settings),
            Self::SendAgentMessage => root::<SendAgentMessage>(settings),
            Self::StartReview => root::<StartReview>(settings),
            Self::AnswerAgentQuestion => root::<AnswerAgentQuestion>(settings),
            Self::SetThreadFollowups => root::<SetThreadFollowups>(settings),
        };
        schema.to_value().as_object().cloned().unwrap_or_default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchReviews {
    /// Text to look for; empty or absent searches nothing and lists by filter alone.
    #[cfg_attr(feature = "schema", schemars(length(max = 200)))]
    pub query: Option<String>,
    pub filter: Option<ReviewFilter>,
    pub offset: Option<u32>,
    pub limit: Option<u16>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GetReview {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub offset: Option<u32>,
    pub limit: Option<u16>,
    pub launch_submission_id: Option<SubmissionIdDto>,
    pub message_submission_id: Option<SubmissionIdDto>,
    pub session_cursor: Option<crate::PageCursorDto>,
    pub session_limit: Option<u16>,
    pub question_id: Option<ResourceIdDto>,
    pub report: Option<ReportRead>,
}

#[derive(Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ReportRead {
    Summary {
        receipt_id: Option<ResourceIdDto>,
    },
    Section {
        receipt_id: Option<ResourceIdDto>,
        offset: Option<crate::SafeCountDto>,
        characters: Option<u32>,
    },
    Versions {
        cursor: Option<String>,
        limit: Option<u16>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GetFindings {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub receipt_id: Option<ResourceIdDto>,
    pub state: Option<FindingState>,
    pub kind: Option<crate::reports::FindingKind>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

/// Which findings of a published version a read returns. A version shows its open findings
/// and records the outcome that retired each finding it closed; it holds nothing about a
/// finding retired by an earlier version.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FindingState {
    Open,
    Retired,
    All,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReadAgentTranscript {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub read: TranscriptRead,
}

#[derive(Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum TranscriptRead {
    Page {
        cursor: Option<String>,
        limit: Option<u16>,
        direction: Option<crate::history::Direction>,
        around_id: Option<HistoryEntryIdDto>,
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
        direction: Option<crate::history::Direction>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SendAgentMessage {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub submission_id: SubmissionIdDto,
    pub text: MessageTextDto,
    pub finding: Option<crate::reports::FeedbackReference>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StartReview {
    pub target: String,
    pub provider: HostProviderDto,
    pub submission_id: SubmissionIdDto,
    pub expected_sha: Option<GitShaDto>,
    pub invocation: Option<crate::launch::Invocation>,
    pub context: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetThreadFollowups {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub run_id: Option<RunIdDto>,
    pub action: FollowupAction,
    pub submission_id: SubmissionIdDto,
    pub expected_generation: Option<RevisionDto>,
    pub threads: Option<Vec<crate::followups::Selection>>,
    pub state: Option<crate::followups::EnrollmentState>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FollowupAction {
    Configure,
    Pause,
    Resume,
    ReviewNow,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AnswerAgentQuestion {
    pub target: String,
    pub session_key: Option<SessionKeyDto>,
    pub request_id: ResourceIdDto,
    pub submission_id: SubmissionIdDto,
    pub answers: std::collections::BTreeMap<String, crate::questions::Values>,
}
