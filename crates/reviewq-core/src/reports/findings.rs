//! `save_finding` and `set_finding_outcome`: a finding's fields, its changes and outcomes, the
//! per-run limit of active findings, and the Markdown checks of the fields a call gives.

use reviewq_protocol::api::reports::{
    FindingBasis, FindingConclusion, FindingKind, FindingLocation, Severity,
};
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_protocol::ids::provider::NoteId;
use reviewq_protocol::ids::{FindingId, GitSha};
use reviewq_protocol::labelled;
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_protocol::tools::reviewing::results::FindingReceipt;
use reviewq_protocol::tools::reviewing::{SaveFinding, SetFindingOutcome};
use rusqlite::{Connection, OptionalExtension, params};

use super::field_checks::{FieldProblem, MarkdownField, check_field};
use super::record_rows::{self, FINDING_COLUMNS, finding_changes, locations_json};
use super::records::{Planned, active_findings, author};
use super::records::{
    Subject, blank, checked, finding_receipt, given, input_revision, write_record, written,
};
use super::{Author, RecordWrite, Reports, WriteRefusal};
use crate::Error;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::sessions::identity::HostProvider;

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
    pub locations: Vec<FindingLocation>,
    pub issue: String,
    pub consequence: String,
    pub evidence: FindingBasis,
    pub proposed_comment: Option<String>,
    /// The GitLab note, as its ID's digits, that the proposed comment replies to. It exists
    /// only with a proposed comment and links the finding to no discussion.
    pub reply_to_note: Option<String>,
    pub details: Option<String>,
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
enum FindingInput {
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
        self.title.len()
            + self.category.as_ref().map_or(0, String::len)
            + self
                .locations
                .iter()
                .map(|location| location.path.len())
                .sum::<usize>()
            + self.issue.len()
            + self.consequence.len()
            + self.evidence.text.len()
            + self.proposed_comment.as_ref().map_or(0, String::len)
            + self.reply_to_note.as_ref().map_or(0, String::len)
            + self.details.as_ref().map_or(0, String::len)
    }
}

/// What became of a finding, as `set_finding_outcome` recorded it. A retiring conclusion
/// (`retires_finding`) removes the finding from the active set.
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
            .is_none_or(|outcome| !retires_finding(outcome.conclusion))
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
    provider: HostProvider,
    caller: CallerLookup,
    input: SaveFinding,
) -> Result<FindingReceipt, Error> {
    let (subject, write) = match finding_input(input)? {
        FindingInput::New(mut fields) => {
            fields.proposed_comment = fields.proposed_comment.take().filter(|text| !blank(text));
            fields.details = fields.details.take().filter(|text| !blank(text));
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
    finding_receipt(
        write_record(reports, provider, caller, subject, write)
            .await?
            .receipt,
    )
}

/// Records what became of a finding already on the run. A retiring outcome removes it from
/// the active set; a keeping outcome on a retired finding reopens it.
///
/// Fails with one field error for an unknown ID, a stale revision, a reopened finding that
/// would take the run past `MAX_ACTIVE_FINDINGS`, or a caller the store cannot bind. Other
/// store errors pass through.
pub async fn set_finding_outcome(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    input: SetFindingOutcome,
) -> Result<FindingReceipt, Error> {
    let assessment = FindingAssessment {
        id: input.id,
        expected_revision: input_revision(input.expected_revision)?,
        outcome: FindingOutcome {
            conclusion: input.outcome,
            reason: input.reason,
            discussion_ids: input
                .discussion_ids
                .into_iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
            checked_sha: input.checked_sha,
        },
    };
    let subject = Subject::Finding(assessment.id);
    let write = RecordWrite::SetFindingOutcome(assessment);
    finding_receipt(
        write_record(reports, provider, caller, subject, write)
            .await?
            .receipt,
    )
}

/// `save_finding`'s input: a new finding without `id`, otherwise a patch of the fields given.
/// An empty `proposedComment`, `replyToNote` or `details` removes the field and
/// `locations: []` clears the locations; a new finding stores no empty text.
fn finding_input(input: SaveFinding) -> Result<FindingInput, Error> {
    let Some(id) = input.id else {
        return Ok(FindingInput::New(FindingFields {
            title: given(input.title)?,
            severity: given(input.severity)?,
            blocking: given(input.blocking)?,
            kind: given(input.kind)?,
            category: input.category,
            locations: input.locations.unwrap_or_default(),
            issue: given(input.issue)?,
            consequence: given(input.consequence)?,
            evidence: given(input.evidence)?,
            proposed_comment: input.proposed_comment.and_then(written),
            reply_to_note: input.reply_to_note.map(reply_target).transpose()?.flatten(),
            details: input.details.and_then(written),
        }));
    };
    Ok(FindingInput::Change {
        id,
        expected_revision: input_revision(given(input.expected_revision)?)?,
        patch: FindingPatch {
            title: input.title,
            severity: input.severity,
            blocking: input.blocking,
            kind: input.kind,
            category: input.category,
            locations: input.locations,
            issue: input.issue,
            consequence: input.consequence,
            evidence: input.evidence,
            proposed_comment: input.proposed_comment.map(written),
            reply_to_note: input.reply_to_note.map(reply_target).transpose()?,
            details: input.details.map(written),
        },
    })
}

/// `replyToNote`: `None` for the empty string that removes it, otherwise the note ID's
/// digits, which the schema already checked.
fn reply_target(text: String) -> Result<Option<String>, Error> {
    match written(text) {
        None => Ok(None),
        Some(text) => NoteId::new(&text)
            .map(|note| Some(note.as_str().to_owned()))
            .map_err(|_| Error::InvalidRequest),
    }
}

pub(crate) fn create(
    db: &Connection,
    caller: &ToolCaller,
    fields: FindingFields,
) -> Result<Result<Planned, WriteRefusal>, Error> {
    if replies_without_comment(&fields) {
        return Ok(Err(WriteRefusal::ReplyWithoutComment));
    }
    let run = caller.lead.run_id().as_str();
    let first = fields.locations.first();
    let matched: Option<i64> = db
        .prepare_cached(
            "SELECT finding FROM report_draft_findings
             WHERE run_id=?1 AND state='active' AND title=?2 AND first_path IS ?3 AND first_line IS ?4
             ORDER BY finding LIMIT 1",
        )?
        .query_row(
            params![
                run,
                fields.title,
                first.map(|location| location.path.as_str()),
                first.and_then(|location| location.line)
            ],
            |row| row.get(0),
        )
        .optional()?;
    let matched = match matched {
        Some(id) => {
            current_finding(db, run, record_rows::finding_id(id)?)?.map(|(record, _)| record)
        }
        None => None,
    };
    if let Some(record) = matched {
        if record.fields != fields {
            return Ok(Err(WriteRefusal::DuplicateFinding { id: record.id }));
        }
        return Ok(Ok(Planned::Finding {
            record: Box::new(record),
            assessed: false,
            changed: false,
        }));
    }
    if active_findings(db, run)? >= MAX_ACTIVE_FINDINGS {
        return Ok(Err(WriteRefusal::TooManyFindings));
    }
    let next: i64 = db
        .prepare_cached(
            "SELECT coalesce(max(finding), 0) + 1 FROM report_draft_findings WHERE run_id=?1",
        )?
        .query_row([run], |row| row.get(0))?;
    let id = record_rows::finding_id(next).map_err(|_| Error::Conflict)?;
    Ok(Ok(Planned::Finding {
        record: Box::new(FindingRecord {
            id,
            revision: RecordRevision::FIRST,
            author: Author::of(caller),
            fields,
            outcome: None,
        }),
        assessed: false,
        changed: true,
    }))
}

pub(crate) fn change(
    db: &Connection,
    run: &str,
    id: FindingId,
    expected: RecordRevision,
    patch: FindingPatch,
) -> Result<Result<Planned, WriteRefusal>, Error> {
    let Some((mut record, active)) = current_finding(db, run, id)? else {
        return Ok(Err(WriteRefusal::UnknownFinding));
    };
    if !patch_changes(&record.fields, &patch) {
        return Ok(Ok(Planned::Finding {
            record: Box::new(record),
            assessed: false,
            changed: false,
        }));
    }
    if let Some(refusal) = stale_finding(db, run, &record, expected)? {
        return Ok(Err(refusal));
    }
    apply(&mut record.fields, patch);
    if replies_without_comment(&record.fields) {
        return Ok(Err(WriteRefusal::ReplyWithoutComment));
    }
    if !active && active_findings(db, run)? >= MAX_ACTIVE_FINDINGS {
        return Ok(Err(WriteRefusal::TooManyFindings));
    }
    if !active {
        record.outcome = None;
    }
    record.revision = record.revision.next().ok_or(Error::Conflict)?;
    Ok(Ok(Planned::Finding {
        record: Box::new(record),
        assessed: false,
        changed: true,
    }))
}

pub(crate) fn assess(
    db: &Connection,
    run: &str,
    assessment: FindingAssessment,
) -> Result<Result<Planned, WriteRefusal>, Error> {
    let Some((mut record, active)) = current_finding(db, run, assessment.id)? else {
        return Ok(Err(WriteRefusal::UnknownFinding));
    };
    if record.outcome.as_ref() == Some(&assessment.outcome) {
        return Ok(Ok(Planned::Finding {
            record: Box::new(record),
            assessed: false,
            changed: false,
        }));
    }
    if let Some(refusal) = stale_finding(db, run, &record, assessment.expected_revision)? {
        return Ok(Err(refusal));
    }
    let reopens = !active && !retires_finding(assessment.outcome.conclusion);
    if reopens && active_findings(db, run)? >= MAX_ACTIVE_FINDINGS {
        return Ok(Err(WriteRefusal::TooManyFindings));
    }
    record.outcome = Some(assessment.outcome);
    record.revision = record.revision.next().ok_or(Error::Conflict)?;
    Ok(Ok(Planned::Finding {
        record: Box::new(record),
        assessed: true,
        changed: true,
    }))
}

pub(crate) fn record_finding(
    db: &Connection,
    caller: &ToolCaller,
    sequence: Revision,
    record: &FindingRecord,
    assessed: bool,
) -> Result<(), Error> {
    let run = caller.lead.run_id().as_str();
    let fields = &record.fields;
    let outcome = record.outcome.as_ref();
    let discussions = outcome
        .map(|outcome| serde_json::to_string(&outcome.discussion_ids))
        .transpose()
        .map_err(|_| Error::Internal)?;
    db.prepare_cached(
        "INSERT INTO report_draft_changes(run_id, sequence, finding, revision, author, severity,
           blocking, kind, title, category, evidence_kind, conclusion, checked_sha,
           outcome_reason, discussion_ids, locations, issue, consequence, evidence,
           proposed_comment, reply_to_note, details)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
    )?
    .execute(params![
        run,
        sequence.as_sqlite_integer(),
        record.id.number(),
        record.revision.as_sqlite_integer(),
        author(caller),
        fields.severity.to_string(),
        fields.blocking,
        fields.kind.to_string(),
        fields.title,
        fields.category,
        fields.evidence.kind.to_string(),
        outcome.map(|outcome| outcome.conclusion.to_string()),
        outcome.and_then(|outcome| outcome.checked_sha.as_ref().map(|sha| sha.as_str())),
        outcome.map(|outcome| outcome.reason.as_str()),
        discussions,
        locations_json(&fields.locations),
        fields.issue,
        fields.consequence,
        fields.evidence.text,
        fields.proposed_comment,
        fields.reply_to_note,
        fields.details,
    ])?;
    let first = fields.locations.first();
    db.prepare_cached(
        "INSERT INTO report_draft_findings(run_id, finding, sequence, outcome_sequence, state,
           title, first_path, first_line)
         VALUES(?1, ?2, ?3, CASE WHEN ?4 THEN ?3 END, ?5, ?6, ?7, ?8)
         ON CONFLICT(run_id, finding) DO UPDATE SET sequence=excluded.sequence,
           outcome_sequence=CASE WHEN ?4 THEN ?3 WHEN ?9 THEN report_draft_findings.outcome_sequence END,
           state=excluded.state, title=excluded.title, first_path=excluded.first_path,
           first_line=excluded.first_line",
    )?
    .execute(params![
        run,
        record.id.number(),
        sequence.as_sqlite_integer(),
        assessed,
        DraftFindingState::of(record).as_str(),
        fields.title,
        first.map(|location| location.path.as_str()),
        first.and_then(|location| location.line),
        outcome.is_some(),
    ])?;
    Ok(())
}

/// The Markdown errors of a new finding's fields.
fn new_finding_errors(fields: &FindingFields) -> Vec<FieldError> {
    [
        ("/issue", MarkdownField::Issue, Some(&fields.issue)),
        (
            "/consequence",
            MarkdownField::Consequence,
            Some(&fields.consequence),
        ),
        (
            "/evidence/text",
            MarkdownField::Evidence,
            Some(&fields.evidence.text),
        ),
        (
            "/proposedComment",
            MarkdownField::ProposedComment,
            fields.proposed_comment.as_ref(),
        ),
        ("/details", MarkdownField::Details, fields.details.as_ref()),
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

/// The finding at its current revision and whether it is active.
fn current_finding(
    db: &Connection,
    run: &str,
    id: FindingId,
) -> Result<Option<(FindingRecord, bool)>, Error> {
    let sql = format!(
        "SELECT f.state='active', {FINDING_COLUMNS} FROM report_draft_findings f
         JOIN report_draft_changes c ON c.run_id=f.run_id AND c.sequence=f.sequence
         WHERE f.run_id=?1 AND f.finding=?2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![run, id.number()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some((record_rows::finding(row, 1)?, row.get(0)?)))
}

/// `StaleRevision` naming the fields that differ between `expected` and `current`, unless
/// `expected` is current.
fn stale_finding(
    db: &Connection,
    run: &str,
    current: &FindingRecord,
    expected: RecordRevision,
) -> Result<Option<WriteRefusal>, Error> {
    if expected == current.revision {
        return Ok(None);
    }
    let sql = format!(
        "SELECT {FINDING_COLUMNS} FROM report_draft_changes c
         WHERE c.run_id=?1 AND c.finding=?2 AND c.revision=?3"
    );
    let earlier = db
        .prepare_cached(&sql)?
        .query_row(
            params![run, current.id.number(), expected.as_sqlite_integer()],
            |row| Ok(record_rows::finding(row, 0)),
        )
        .optional()?
        .transpose()?;
    Ok(Some(WriteRefusal::StaleRevision {
        current: current.revision,
        changed: earlier.map_or_else(Vec::new, |earlier| finding_changes(&earlier, current)),
    }))
}

/// Whether any field `patch` gives differs from `fields`.
fn patch_changes(fields: &FindingFields, patch: &FindingPatch) -> bool {
    fn differs<T: PartialEq>(given: Option<&T>, stored: &T) -> bool {
        given.is_some_and(|given| given != stored)
    }
    differs(patch.title.as_ref(), &fields.title)
        || differs(patch.severity.as_ref(), &fields.severity)
        || differs(patch.blocking.as_ref(), &fields.blocking)
        || differs(patch.kind.as_ref(), &fields.kind)
        || patch
            .category
            .as_ref()
            .is_some_and(|category| fields.category.as_ref() != Some(category))
        || differs(patch.locations.as_ref(), &fields.locations)
        || differs(patch.issue.as_ref(), &fields.issue)
        || differs(patch.consequence.as_ref(), &fields.consequence)
        || differs(patch.evidence.as_ref(), &fields.evidence)
        || differs(patch.proposed_comment.as_ref(), &fields.proposed_comment)
        || differs(patch.reply_to_note.as_ref(), &fields.reply_to_note)
        || differs(patch.details.as_ref(), &fields.details)
}

/// Whether `fields` name a note for the proposed comment to reply to without a proposed
/// comment. The one rule of the reply target: it exists only with a comment, so a write that
/// would leave one alone is refused, and `apply` removes it with the comment.
fn replies_without_comment(fields: &FindingFields) -> bool {
    fields.reply_to_note.is_some() && fields.proposed_comment.is_none()
}

/// Stores each field `patch` gives. Removing the proposed comment also removes the reply
/// target unless the patch names one, which `replies_without_comment` then refuses.
fn apply(fields: &mut FindingFields, patch: FindingPatch) {
    let FindingPatch {
        title,
        severity,
        blocking,
        kind,
        category,
        locations,
        issue,
        consequence,
        evidence,
        proposed_comment,
        reply_to_note,
        details,
    } = patch;
    if let Some(value) = title {
        fields.title = value;
    }
    if let Some(value) = severity {
        fields.severity = value;
    }
    if let Some(value) = blocking {
        fields.blocking = value;
    }
    if let Some(value) = kind {
        fields.kind = value;
    }
    if let Some(value) = category {
        fields.category = Some(value);
    }
    if let Some(value) = locations {
        fields.locations = value;
    }
    if let Some(value) = issue {
        fields.issue = value;
    }
    if let Some(value) = consequence {
        fields.consequence = value;
    }
    if let Some(value) = evidence {
        fields.evidence = value;
    }
    if let Some(value) = proposed_comment {
        if value.is_none() && reply_to_note.is_none() {
            fields.reply_to_note = None;
        }
        fields.proposed_comment = value;
    }
    if let Some(value) = reply_to_note {
        fields.reply_to_note = value;
    }
    if let Some(value) = details {
        fields.details = value;
    }
}

/// Whether `conclusion` takes the finding off the active set: fixed, withdrawn or superseded.
pub(crate) fn retires_finding(conclusion: FindingConclusion) -> bool {
    matches!(
        conclusion,
        FindingConclusion::Fixed
            | FindingConclusion::ClarifiedWithdrawn
            | FindingConclusion::Superseded
    )
}
