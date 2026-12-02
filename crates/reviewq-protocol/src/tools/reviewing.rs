//! The six reviewing tool inputs. Each is one flat object; its doc comments are the descriptions the
//! model reads in the generated schema.

use serde::{Deserialize, Serialize};

use crate::api::reports::{
    ClosingVerdict, DiscussionAssessment, FindingBasis, FindingConclusion, FindingKind,
    FindingLocation, NoteSection, ReportRevision, Severity,
};
use crate::ids::{DiscussionId, FindingId, GitSha, PageCursor};

pub mod results;

/// Longest finding title or `title` section, in characters.
pub(crate) const MAX_TITLE_CHARS: usize = 200;
/// Longest finding category, in characters.
pub(crate) const MAX_CATEGORY_CHARS: usize = 48;
/// Longest title of an `extra` section, in characters.
pub(crate) const MAX_EXTRA_TITLE_CHARS: usize = 120;
/// Most locations one finding names.
pub(crate) const MAX_LOCATIONS: usize = 8;
/// Most finding IDs one `read_draft` call reads in full.
pub(crate) const MAX_READ_IDS: usize = 10;
/// Most discussion IDs one outcome names.
pub(crate) const MAX_DISCUSSION_IDS: usize = 10;
/// Most assessments one `submit_review` call carries.
pub const MAX_ASSESSMENTS: usize = 10;
/// Longest finding `details`: 16 KiB of UTF-8.
pub(crate) const MAX_DETAILS_BYTES: usize = 16 * 1024;
/// Longest section body: 32 KiB of UTF-8.
pub(crate) const MAX_NOTE_BODY_BYTES: usize = 32 * 1024;
/// Largest tool input, as compact JSON: 128 KiB.
pub const MAX_TOOL_INPUT_BYTES: usize = 128 * 1024;

/// How many report sections `save_section` writes, which bounds one read of `sections`.
const NOTE_SECTIONS: usize = 10;

/// Saves a new finding, or changes the finding named by `id`. A new finding gives `title`,
/// `severity`, `blocking`, `kind`, `issue`, `consequence` and `evidence`. A change gives
/// `id`, `expectedRevision` and only the fields it changes.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SaveFinding {
    /// The finding to change. Leave it out to save a new finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "FindingId")]
    pub id: Option<FindingId>,
    /// The revision you last read of the finding named by `id`. Required with `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64", range(min = 1, max = crate::ids::numbers::MAX_JSON_INTEGER))]
    pub expected_revision: Option<u64>,
    /// One line naming the problem, without a severity label such as `P1 –`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = MAX_TITLE_CHARS))]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Severity")]
    pub severity: Option<Severity>,
    /// Whether the lead holds the merge on this finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub blocking: Option<bool>,
    /// `functional` or `quality`. Security and correctness concerns are functional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "FindingKind")]
    pub kind: Option<FindingKind>,
    /// A one-line label without `·`, such as Security or Tests. Defaults to the kind's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = MAX_CATEGORY_CHARS))]
    pub category: Option<String>,
    /// The files the finding points at. An empty list removes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<FindingLocation>", length(max = MAX_LOCATIONS))]
    pub locations: Option<Vec<FindingLocation>>,
    /// Markdown starting with a paragraph: what is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = crate::api::reports::MAX_FINDING_TEXT_BYTES))]
    pub issue: Option<String>,
    /// Markdown starting with a paragraph: why it matters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = crate::api::reports::MAX_FINDING_TEXT_BYTES))]
    pub consequence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "FindingBasis")]
    pub evidence: Option<FindingBasis>,
    /// Markdown starting with a paragraph: the comment the lead would post, concise and
    /// brief. Every finding still open needs one before `submit_review`. An empty string
    /// removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(max = crate::api::reports::MAX_FINDING_TEXT_BYTES))]
    pub proposed_comment: Option<String>,
    /// When the proposed comment answers an existing GitLab comment, that comment's note ID
    /// on this merge request, such as `123456`; leave it out for a new comment. It needs a
    /// proposed comment, saved before or in the same call, and removing the comment removes
    /// it. An empty string removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "crate::tools::reply_to_note_schema")]
    pub reply_to_note: Option<String>,
    /// Markdown for diagrams, tables and longer reasoning, shown after the evidence. An empty
    /// string removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(max = MAX_DETAILS_BYTES))]
    pub details: Option<String>,
}

/// Sets what became of a finding already saved.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SetFindingOutcome {
    pub id: FindingId,
    /// The revision you last read of this finding.
    #[schemars(range(min = 1, max = crate::ids::numbers::MAX_JSON_INTEGER))]
    pub expected_revision: u64,
    /// `fixed`, `clarified_withdrawn` and `superseded` retire the finding. The others keep it
    /// active.
    pub outcome: FindingConclusion,
    /// One line saying what you checked.
    #[schemars(length(min = 1, max = crate::api::reports::MAX_REASON_CHARS))]
    pub reason: String,
    /// The GitLab discussions this outcome answers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_DISCUSSION_IDS), extend("uniqueItems" = true))]
    pub discussion_ids: Vec<DiscussionId>,
    /// The commit you checked, when it differs from the revision you give to submit_review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "GitSha")]
    pub checked_sha: Option<GitSha>,
}

/// Replaces one section of the report.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SaveSection {
    /// `title` is the report's title, on one line. `summary` says what the MR does in at most
    /// four plain paragraphs and `rationale` gives the reason for the verdict in one. `flow` is
    /// a Mermaid diagram of the principal code and data flow in a fenced block that opens with
    /// a line ```mermaid, then a short explanation. `changes` is a table with the two columns
    /// Before and After, then a table with the columns Affected operation, What changes and
    /// Source. `threads`, `questions`, `verification` and `publication` fill the report
    /// sections of those names, and `extra` adds a section under its own title. A first
    /// version or a full review needs `summary`, `rationale`, `flow`, `changes` and
    /// `verification`, and once saved they cannot be removed.
    pub section: NoteSection,
    /// One line naming an `extra` section. Required for `extra` and only for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = MAX_EXTRA_TITLE_CHARS))]
    pub title: Option<String>,
    /// The section's Markdown. An empty body removes the section, except a required one.
    #[schemars(length(max = MAX_NOTE_BODY_BYTES))]
    pub body: String,
    /// The revision you last read of this section. Required once the section exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64", range(min = 1, max = crate::ids::numbers::MAX_JSON_INTEGER))]
    pub expected_revision: Option<u64>,
}

/// Reads the saved findings and sections. With no field it returns the short list. Give `ids`
/// or `sections`, not both.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ReadDraft {
    /// Findings to read in full. Leave out `sections` when you give these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_READ_IDS), extend("uniqueItems" = true))]
    pub ids: Vec<FindingId>,
    /// Sections to read in full. `extra` reads every extra section. Leave out `ids` when you give
    /// these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = NOTE_SECTIONS), extend("uniqueItems" = true))]
    pub sections: Vec<NoteSection>,
    /// The cursor a previous result returned. Send it with the same `ids` or `sections`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "PageCursor")]
    pub cursor: Option<PageCursor>,
}

/// Closes the review and publishes a version. A first or full review needs `verdict`,
/// `revision` and the `summary`, `rationale`, `flow`, `changes` and `verification` sections; a
/// selected-thread check needs one entry in `assessments` per selected discussion.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubmitReview {
    /// Required for a first version and a full review. Otherwise it defaults to the current
    /// version's verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ClosingVerdict")]
    pub verdict: Option<ClosingVerdict>,
    /// The reviewed commit. Required for a first version and a full review. ReviewQ binds a
    /// selected-thread check's commit itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ReportRevision")]
    pub revision: Option<ReportRevision>,
    /// Publish a full review of the whole MR. Every active finding of the last version must
    /// then be changed or given an outcome.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_review: bool,
    /// One per selected discussion of a selected-thread check, and only there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_ASSESSMENTS))]
    pub assessments: Vec<DiscussionAssessment>,
}

// A stored version can also read `not_specified`: a version that states no verdict, whose report
// leaves the verdict line out. A first version or a full review always states one of these
// three. An update or a selected-thread check that states none carries its parent's verdict,
// `not_specified` included, so a call never states that value itself and the schema offers no
// other.

/// Pauses the review until the user replies to a question that must be answered before the
/// review can be submitted. It publishes nothing.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct WaitForUser {
    /// The question, and what the review waits on. Ask it in your reply as well: the user is
    /// told only that the review needs input.
    #[schemars(length(min = 1, max = crate::api::reports::MAX_REASON_CHARS))]
    pub question: String,
}

/// One validated tool input, as `validate_ledger_input` returns it.
#[derive(Debug)]
pub enum ReviewingInput {
    SaveFinding(SaveFinding),
    SetFindingOutcome(SetFindingOutcome),
    SaveSection(SaveSection),
    ReadDraft(ReadDraft),
    SubmitReview(SubmitReview),
    WaitForUser(WaitForUser),
}
