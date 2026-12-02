//! `save_finding` and `set_finding_outcome`: a finding's fields, its changes and outcomes, the
//! per-run limit of active findings, and the Markdown checks of the fields a call gives.

use reviewq_protocol::api::reports::{FindingConclusion, FindingKind, Severity};
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_protocol::ids::{FindingId, GitSha};
use reviewq_protocol::labelled;
use reviewq_protocol::tools::field_errors::FieldError;

use super::field_checks::{FieldProblem, MarkdownField, check_field};
use super::records::{Subject, blank, checked, write_record};
use super::{
    Author, CallBinding, FindingBasis, FindingDetails, FindingLocation, RecordWrite, Recorded,
    Reports,
};
use crate::Error;

labelled!(
    /// Whether a saved finding is in the run's active set, as its draft row stores it.
    DraftFindingState {
        Active => "active",
        Retired => "retired",
    }
);

/// Active findings one run may hold. The store refuses a write that would exceed it.
pub const MAX_ACTIVE_FINDINGS: u32 = 200;

/// Every field of a finding at one revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingFields {
    pub title: String,
    pub severity: Severity,
    pub blocking: bool,
    pub kind: FindingKind,
    /// `None` shows [`default_category`].
    pub category: Option<String>,
    /// Locations, issue, consequence, evidence, proposed comment and details.
    pub body: FindingDetails,
}

/// The fields a change gives. Each field is `None` when the input left it out, which keeps
/// the stored value, and `Some(value)` when the input gave it, which stores `value` in the
/// field of the same name in `FindingFields`. So applying a patch is one assignment per given
/// field.
///
/// The optional fields can be removed: a present empty list clears the locations
/// (`Some(vec![])`), and a present empty string removes `proposedComment`, `replyToNote` or
/// `details` (`Some(None)`). `Some(Some(text))` never holds empty text. Removing the proposed
/// comment also removes the reply target, unless the patch names one, which the store then
/// refuses with `WriteRefusal::ReplyWithoutComment`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FindingPatch {
    pub title: Option<String>,
    pub severity: Option<Severity>,
    pub blocking: Option<bool>,
    pub kind: Option<FindingKind>,
    pub category: Option<String>,
    pub locations: Option<Vec<FindingLocation>>,
    pub issue: Option<String>,
    pub consequence: Option<String>,
    pub evidence: Option<FindingBasis>,
    pub proposed_comment: Option<Option<String>>,
    pub reply_to_note: Option<Option<String>>,
    pub details: Option<Option<String>>,
}

/// `save_finding`'s input: a new finding, or a change to one already saved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FindingInput {
    /// Saved without `id`. ReviewQ assigns the next unused ID.
    New(FindingFields),
    /// Changes the fields `patch` gives on the finding `id`.
    Change {
        id: FindingId,
        expected_revision: RecordRevision,
        patch: FindingPatch,
    },
}

impl FindingFields {
    /// The UTF-8 bytes of the authored text: title, category, location paths, issue,
    /// consequence, evidence, proposed comment, reply target and details.
    pub fn text_bytes(&self) -> usize {
        let body = &self.body;
        self.title.len()
            + self.category.as_ref().map_or(0, String::len)
            + body
                .locations
                .iter()
                .map(|location| location.path.len())
                .sum::<usize>()
            + body.issue.len()
            + body.consequence.len()
            + body.evidence.text.len()
            + body.proposed_comment.as_ref().map_or(0, String::len)
            + body.reply_to_note.as_ref().map_or(0, String::len)
            + body.details.as_ref().map_or(0, String::len)
    }
}

/// What became of a finding, as `set_finding_outcome` recorded it. A retiring conclusion
/// (`FindingConclusion::retires_finding`) removes the finding from the active set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingOutcome {
    pub conclusion: FindingConclusion,
    /// One line of 1–1,024 characters.
    pub reason: String,
    pub discussion_ids: Vec<String>,
    /// The revision the agent checked, when it gave one. Publishing falls back to the closing
    /// call's reviewed SHA, then to unknown.
    pub checked_sha: Option<GitSha>,
}

/// A finding at its current revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingRecord {
    pub id: FindingId,
    pub revision: RecordRevision,
    pub author: Author,
    pub fields: FindingFields,
    /// The latest outcome. Changing a retired finding reopens it and clears its outcome.
    pub outcome: Option<FindingOutcome>,
}

impl DraftFindingState {
    /// The stored state of `record`: active unless its outcome retires it.
    pub(crate) fn of(record: &FindingRecord) -> Self {
        if record.is_active() {
            Self::Active
        } else {
            Self::Retired
        }
    }
}

impl FindingRecord {
    /// Whether the finding is in the active set: no outcome, or one that keeps it.
    pub fn is_active(&self) -> bool {
        self.outcome
            .as_ref()
            .is_none_or(|outcome| !outcome.conclusion.retires_finding())
    }
}

/// `set_finding_outcome`: records what became of a finding already on the run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingAssessment {
    pub id: FindingId,
    pub expected_revision: RecordRevision,
    pub outcome: FindingOutcome,
}

/// The category a finding shows when it names none: its kind's name.
pub fn default_category(kind: FindingKind) -> &'static str {
    match kind {
        FindingKind::Functional => "Functional",
        FindingKind::Quality => "Quality",
    }
}

/// Files or changes one finding. Returns the record's ID and revision, and the run so the
/// caller can settle it. A `proposedComment` or `details` of only whitespace is left out of
/// a new finding and removes the field in a change.
///
/// Fails with `InvalidFields` listing every Markdown field that breaks a rule, with nothing
/// written; or with one field error for a store refusal: an unknown ID, a stale revision, a
/// duplicate of an active finding, a run already at `MAX_ACTIVE_FINDINGS`, a reply target on a
/// finding left without a proposed comment, or a caller that is neither the run's lead nor a
/// verified child of it. Other store errors pass through.
pub async fn save_finding(
    reports: &Reports<'_>,
    binding: CallBinding,
    input: FindingInput,
) -> Result<Recorded, Error> {
    let (subject, write) = match input {
        FindingInput::New(mut fields) => {
            let body = &mut fields.body;
            body.proposed_comment = body.proposed_comment.take().filter(|text| !blank(text));
            body.details = body.details.take().filter(|text| !blank(text));
            checked(new_finding_errors(&fields))?;
            (
                Subject::NewFinding,
                RecordWrite::CreateFinding(Box::new(fields)),
            )
        }
        FindingInput::Change {
            id,
            expected_revision,
            mut patch,
        } => {
            for field in [&mut patch.proposed_comment, &mut patch.details] {
                if let Some(text) = field
                    && text.as_deref().is_some_and(blank)
                {
                    *text = None;
                }
            }
            checked(patch_errors(&patch))?;
            let write = RecordWrite::ChangeFinding {
                id,
                expected_revision,
                patch: Box::new(patch),
            };
            (Subject::Finding(id), write)
        }
    };
    write_record(reports, binding, subject, write).await
}

/// Records what became of a finding already on the run. A retiring outcome removes it from
/// the active set; a keeping outcome on a retired finding reopens it.
///
/// Fails with one field error for an unknown ID, a stale revision, a reopened finding that
/// would take the run past `MAX_ACTIVE_FINDINGS`, or a caller the store cannot bind. Other
/// store errors pass through.
pub async fn set_finding_outcome(
    reports: &Reports<'_>,
    binding: CallBinding,
    assessment: FindingAssessment,
) -> Result<Recorded, Error> {
    let subject = Subject::Finding(assessment.id);
    write_record(
        reports,
        binding,
        subject,
        RecordWrite::SetFindingOutcome(assessment),
    )
    .await
}

/// The Markdown errors of a new finding's fields.
fn new_finding_errors(fields: &FindingFields) -> Vec<FieldError> {
    let body = &fields.body;
    [
        ("/issue", MarkdownField::Issue, Some(&body.issue)),
        (
            "/consequence",
            MarkdownField::Consequence,
            Some(&body.consequence),
        ),
        (
            "/evidence/text",
            MarkdownField::Evidence,
            Some(&body.evidence.text),
        ),
        (
            "/proposedComment",
            MarkdownField::ProposedComment,
            body.proposed_comment.as_ref(),
        ),
        ("/details", MarkdownField::Details, body.details.as_ref()),
    ]
    .into_iter()
    .filter_map(|(path, field, text)| field_error(path, field, text?))
    .collect()
}

/// The Markdown errors of the fields a change gives. A removed field carries no text.
fn patch_errors(patch: &FindingPatch) -> Vec<FieldError> {
    [
        ("/issue", MarkdownField::Issue, patch.issue.as_ref()),
        (
            "/consequence",
            MarkdownField::Consequence,
            patch.consequence.as_ref(),
        ),
        (
            "/evidence/text",
            MarkdownField::Evidence,
            patch.evidence.as_ref().map(|evidence| &evidence.text),
        ),
        (
            "/proposedComment",
            MarkdownField::ProposedComment,
            patch.proposed_comment.as_ref().and_then(Option::as_ref),
        ),
        (
            "/details",
            MarkdownField::Details,
            patch.details.as_ref().and_then(Option::as_ref),
        ),
    ]
    .into_iter()
    .filter_map(|(path, field, text)| field_error(path, field, text?))
    .collect()
}

/// The error of one authored field at `path`, if it breaks a rule. Empty text is a removal
/// and is not checked.
pub(super) fn field_error(path: &str, field: MarkdownField, text: &str) -> Option<FieldError> {
    if text.is_empty() {
        return None;
    }
    check_field(field, text)
        .err()
        .map(|problem| problem_error(path, problem))
}

/// A Markdown problem as the field error at `path`. The problem's message names its line.
fn problem_error(path: &str, problem: FieldProblem) -> FieldError {
    FieldError::new(path, problem.to_string())
}
