//! The tool list as plain data: every tool an agent can call, its group, route, description,
//! input schema and time limit.

use std::sync::LazyLock;

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value};

use crate::labelled;

pub mod action;
pub mod calls;
pub mod deadlines;
pub mod field_errors;
pub mod managing;
pub mod reviewing;
pub mod validate;

/// Largest JSON text of one tool's result, the text the model reads, on both hosts. A
/// `read_draft` page is the largest result. The store budgets a page at 64 KiB of the
/// UTF-8 text of its records, or one record alone when it is larger, at most about 80 KiB;
/// escaping a control character as `\u00XX` grows that text at most sixfold, to 480 KiB. The
/// rest of a page is not budgeted but is bounded: at most 200 finding lines and 21 note lines,
/// or 10 findings and 21 notes, each with an ID and author of at most 512 bytes, under 300 KiB
/// escaped. So a full page always fits, and a refusal, at most 51 short field errors, does too.
pub const MAX_TOOL_RESULT_BYTES: usize = 1024 * 1024;

/// The schema pattern of `save_finding`'s `replyToNote`, which field errors name in plain
/// words: a note ID as `NoteId` accepts it, or an empty string, which removes it.
pub(crate) const REPLY_TO_NOTE_PATTERN: &str = "^([1-9][0-9]{0,18})?$";

/// Every tool, in today's order: the six reviewing tools, the action tool, the eight
/// management tools.
pub const TOOLS: [Tool; 15] = [
    Tool::SaveFinding,
    Tool::SetFindingOutcome,
    Tool::SaveSection,
    Tool::ReadDraft,
    Tool::SubmitReview,
    Tool::WaitForUser,
    Tool::TrackPosting,
    Tool::SearchReviews,
    Tool::GetReview,
    Tool::GetFindings,
    Tool::ReadAgentTranscript,
    Tool::SendAgentMessage,
    Tool::StartReview,
    Tool::AnswerAgentQuestion,
    Tool::SetThreadFollowups,
];

/// Each tool's input schema, computed once, in `TOOLS` order. The action tool has none here.
static INPUT_SCHEMAS: LazyLock<[Option<Map<String, Value>>; 15]> =
    LazyLock::new(|| TOOLS.map(|tool| tool.input_schema_in(SchemaSettings::draft2020_12())));

labelled!(
    /// Every tool an agent can call. The text is the tool name, which a stored tool call keeps.
    Tool {
        SaveFinding => "save_finding",
        SetFindingOutcome => "set_finding_outcome",
        SaveSection => "save_section",
        ReadDraft => "read_draft",
        SubmitReview => "submit_review",
        WaitForUser => "wait_for_user",
        TrackPosting => "track_posting",
        SearchReviews => "search_reviews",
        GetReview => "get_review",
        GetFindings => "get_findings",
        ReadAgentTranscript => "read_agent_transcript",
        SendAgentMessage => "send_agent_message",
        StartReview => "start_review",
        AnswerAgentQuestion => "answer_agent_question",
        SetThreadFollowups => "set_thread_followups",
    }
);

impl Tool {
    /// The tool name every host registers.
    pub const fn name(self) -> &'static str {
        self.as_str()
    }

    pub const fn group(self) -> ToolGroup {
        match self {
            Self::SaveFinding
            | Self::SetFindingOutcome
            | Self::SaveSection
            | Self::ReadDraft
            | Self::SubmitReview
            | Self::WaitForUser => ToolGroup::Reviewing,
            Self::TrackPosting => ToolGroup::Action,
            Self::SearchReviews
            | Self::GetReview
            | Self::GetFindings
            | Self::ReadAgentTranscript
            | Self::SendAgentMessage
            | Self::StartReview
            | Self::AnswerAgentQuestion
            | Self::SetThreadFollowups => ToolGroup::Managing,
        }
    }

    /// Whether a call changes something: a reviewing call that saves, the action tool, and a
    /// management call that must carry the same `submissionId` when repeated.
    pub const fn changes(self) -> bool {
        !matches!(
            self,
            Self::ReadDraft
                | Self::SearchReviews
                | Self::GetReview
                | Self::GetFindings
                | Self::ReadAgentTranscript
        )
    }

    /// Whether an accepted call of this tool is stored with its result as a tool call, so a
    /// repeat of the call returns it unchanged. Only the reviewing tools that save are.
    pub const fn is_recorded(self) -> bool {
        matches!(self.group(), ToolGroup::Reviewing) && self.changes()
    }

    /// A reviewing tool's route segment under `/api/v1/tools/reviewing/`: its name with hyphens.
    pub fn route(self) -> Option<String> {
        matches!(self.group(), ToolGroup::Reviewing).then(|| self.name().replace('_', "-"))
    }

    /// The description the model reads.
    pub const fn description(self) -> &'static str {
        match self {
            Self::SaveFinding => {
                "Saves one confirmed finding of this review, or changes a finding already saved. Call it as soon as a finding is confirmed rather than at the end. A new finding leaves out id and expectedRevision and must give title, severity, blocking, kind, issue, consequence and evidence; category, locations, proposedComment, replyToNote and details are optional. proposedComment is the comment you would post on GitLab, concise and brief; it can be added in a later call, but submit_review is refused while a finding still open has none. When the proposed comment answers an existing GitLab comment, name that comment's note ID in replyToNote; leave it out for a new comment. A change gives id, the expectedRevision you last read, and only the fields it changes. Saving posts nothing to GitLab. Returns the finding's ID, its revision and how many findings and sections changed since the last published version. A refused call saves nothing and says what to correct."
            }
            Self::SetFindingOutcome => {
                "Sets what became of a finding already saved, such as one from an earlier version of the report, once you have checked it again. Give its id, the expectedRevision you last read, an outcome and a one-line reason; discussionIds and checkedSha are optional. fixed, clarified_withdrawn and superseded retire the finding, while partly_addressed, still_present and unverified keep it active. A full review must set an outcome for, or change with save_finding, every finding that is active on the current version. Returns the finding's ID, its revision and how many findings and sections changed since the last published version. A refused call saves nothing and says what to correct."
            }
            Self::SaveSection => {
                "Writes one section of the report, replacing its earlier text. Give section and body. title is the report's title; summary says what the MR does; rationale gives the reason for the verdict; flow is a Mermaid diagram of the principal code and data flow in a fenced block that opens with a line ```mermaid, then a short explanation, and is refused without a diagram the page can draw; changes is a table with the two columns Before and After, then a table with the columns Affected operation, What changes and Source, and is refused without both tables; threads says what became of earlier review threads; questions holds open questions and decisions; verification says what you checked and what you could not; publication says which comments were posted or held back; extra is any other section, under its own title, that no other section covers. A first or full review cannot be submitted until the summary, rationale, flow, changes and verification sections are saved, and once saved they cannot be removed. Leave out expectedRevision when you first write a section, and give the revision you last read once it exists. An empty body removes any other section. Returns the section, its revision and how many findings and sections changed since the last published version. A refused call saves nothing and says what to correct."
            }
            Self::ReadDraft => {
                "Reads the findings and sections saved for this review, including those not yet published. With no input it returns a short list: the current version, the open review pass and what it still needs, one line per active finding under findings and one per saved section under sections, each with its revision. To read them in full, give ids (at most 10) or sections, not both, and pass a returned cursor back with the same input to read the rest."
            }
            Self::SubmitReview => {
                "Closes the review and publishes a new version of the report from the saved findings and sections; while a review is open, only this call shows the user what was saved. For the lead agent only. A first or full review needs verdict, which is approve, request_changes or blocked, and revision: {\"sha\":\"<full SHA of the reviewed commit>\"}, or {\"sha\":null,\"reason\":\"...\"} when it is unknown. A first or full review also needs the summary, rationale, flow, changes and verification sections, so save them with save_section first. A full review of a report that already has a version also needs each finding active on that version changed with save_finding or given an outcome with set_finding_outcome first. Every review needs a proposedComment, concise and brief, on each finding still open, whether new or kept from an earlier version, so add a missing one with save_finding first. A selected-thread check needs one assessment per selected discussion and takes no fullReview; ReviewQ sets its revision, and verdict is optional. With no review open, verdict and revision default to the current version's, and fullReview:true makes the call a full review. Returns the version's receipt and which findings are new, updated, retired or carried. A refused call says what to do next."
            }
            Self::WaitForUser => {
                "Pauses the review until the user replies, so your turn can end without submitting it. ReviewQ tells the user only that the review needs input, so give your question as question and also ask it in your reply. This is not your host's own question prompt: it does not ask the user anything for you. For the lead agent only, and refused when no review is open. It publishes nothing and keeps everything saved; once the user replies, submit the review with submit_review. Returns the paused review pass and how many findings and sections changed since the last published version."
            }
            Self::TrackPosting => action::TRACK_POSTING_DESCRIPTION,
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

    /// The tool's input schema, the one every host registers and the validator checks, or
    /// `None` for the action tool, whose schema the Claude plugin writes itself.
    pub fn input_schema(self) -> Option<&'static Map<String, Value>> {
        let index = TOOLS.iter().position(|tool| *tool == self)?;
        INPUT_SCHEMAS[index].as_ref()
    }

    /// The deadline of a call of this tool and what the model reads when it passes.
    pub fn deadline(self) -> deadlines::ToolDeadline {
        deadlines::tool_deadline(self)
    }

    /// The tool a host registered as `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    /// The tool's input schema in the draft `settings` name, as the call's input is read, or
    /// `None` for the action tool. The Claude plugin's draft 7 fallback is checked against it.
    pub fn input_schema_in(self, settings: SchemaSettings) -> Option<Map<String, Value>> {
        let mut schema = match self {
            Self::SaveFinding => root::<reviewing::SaveFinding>(settings),
            Self::SetFindingOutcome => root::<reviewing::SetFindingOutcome>(settings),
            Self::SaveSection => root::<reviewing::SaveSection>(settings),
            Self::ReadDraft => root::<reviewing::ReadDraft>(settings),
            Self::SubmitReview => root::<reviewing::SubmitReview>(settings),
            Self::WaitForUser => root::<reviewing::WaitForUser>(settings),
            Self::TrackPosting => return None,
            Self::SearchReviews => root::<managing::SearchReviews>(settings),
            Self::GetReview => root::<managing::GetReview>(settings),
            Self::GetFindings => root::<managing::GetFindings>(settings),
            Self::ReadAgentTranscript => root::<managing::ReadAgentTranscript>(settings),
            Self::SendAgentMessage => root::<managing::SendAgentMessage>(settings),
            Self::StartReview => root::<managing::StartReview>(settings),
            Self::AnswerAgentQuestion => root::<managing::AnswerAgentQuestion>(settings),
            Self::SetThreadFollowups => root::<managing::SetThreadFollowups>(settings),
        };
        if matches!(self.group(), ToolGroup::Reviewing) {
            adapt_strings(&mut schema);
            schema = sorted(schema);
        }
        schema.as_object().cloned()
    }
}

/// Which way a tool reaches ReviewQ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolGroup {
    /// The six tools that file the report, on the MCP server and the Claude plugin.
    Reviewing,
    /// The Claude plugin's publication-action tool, served by the action routes.
    Action,
    /// The eight tools that manage reviews, on the MCP server and the plugin's bridge.
    Managing,
}

/// One self-contained schema of `T` as it is read, which a host registers as a tool's input
/// schema as is.
fn root<T: JsonSchema>(settings: SchemaSettings) -> Value {
    settings
        .for_deserialize()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

/// Native tool inputs arrive as UTF-8, so UTF-16 surrogates cannot reach these patterns, and
/// the Rust regex engine rejects them. A string bounded only in bytes also gets that bound as
/// its character maximum, which the model reads. A description wrapped across doc-comment lines
/// reads as one paragraph.
fn adapt_strings(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            if let Some(Value::String(description)) = object.get_mut("description") {
                *description = description
                    .split("\n\n")
                    .map(|paragraph| paragraph.replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("\n\n");
            }
            if let Some(Value::String(pattern)) = object.get_mut("pattern") {
                *pattern = pattern.replace(r"\ud800-\udfff", "");
            }
            if let Some(bytes) = object.get("maxUtf8Bytes").cloned()
                && !object.contains_key("maxLength")
            {
                object.insert("maxLength".into(), bytes);
            }
            object.values_mut().for_each(adapt_strings);
        }
        Value::Array(items) => items.iter_mut().for_each(adapt_strings),
        _ => (),
    }
}

/// The schema with every object's keys in byte order, the order the reviewing tools' schemas
/// have always been listed in.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<_> = object.into_iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sorted(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// `save_finding`'s `replyToNote`: a note ID, or an empty string to remove it.
pub(crate) fn reply_to_note_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": REPLY_TO_NOTE_PATTERN })
}
