//! Publishing: `submit_review`'s closing checks, composing outside any transaction, the
//! conditional commit with at most three recomposes on a stale snapshot and the display index
//! after it. Every finding still open holds a proposed comment, which `submit_review` checks
//! and the reason an unfinished review gives names when one is missing. A full review touches
//! every finding active on the current version.

use std::cmp::Reverse;
use std::fmt::{self, Display, Formatter};

use reviewq_protocol::api::reports::{
    ClosingVerdict, Coverage, FailureKind, Publication, Verdict, VersionKind, VersionState,
};
use reviewq_protocol::ids::{FindingId, ReceiptId, ReportHash, ResourceId, RunId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_protocol::tools::reviewing::{self, results};

use super::compose::{self, checked_revision, recorded_outcome, state};
use super::records::given;
use super::refusals::root;
use super::sections::{missing, named};
use super::{
    ClosingCommit, ClosingRead, ClosingSnapshot, CommitKind, DraftSnapshot, FailureRecord,
    NewVersion, PublishCommit, PublishOutcome, Reports, SnapshotFinding, SnapshotGuard,
    VersionFacts,
};
use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::reports::rules::{ClosingError, ClosingFacts, closing_kind, untouched_findings};
use crate::reports::{Assessment, FindingEdit, ReportEdits, ReportSummary, RevisionEvidence};
use reviewq_protocol::api::followups::ResultKind;

/// Recomposes after a stale snapshot before a publish gives up.
pub(super) const MAX_RECOMPOSES: usize = 3;
/// Largest composed report text, in UTF-8 bytes.
const MAX_COMPOSED_BYTES: usize = 4 * 1024 * 1024;
/// Records a refusal for size names, largest first.
const NAMED_RECORDS: usize = 3;

/// `submit_review`'s input as the closing checks read it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ClosingCall {
    pub verdict: Option<Verdict>,
    pub revision: Option<RevisionEvidence>,
    pub full_review: bool,
    /// Only in a selected-thread pass: one per selected discussion.
    pub assessments: Vec<Assessment>,
}

/// The acknowledgement of a closing call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmitReceipt {
    /// The version published, or the current one for an `unchanged` batch result.
    pub receipt: ReceiptId,
    /// That version's SHA-256.
    pub sha256: ReportHash,
    pub summary: ClosingSummary,
}

/// Everything in a closing acknowledgement except the version's identity, which the commit
/// assigns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClosingSummary {
    /// `Final` when a version was published, `Unchanged` when the batch result added none.
    pub result: ResultKind,
    pub new: Vec<FindingId>,
    pub updated: Vec<FindingId>,
    pub retired: Vec<FindingId>,
    pub carried: u32,
    /// Findings a subagent saved or changed since the parent version.
    pub by_subagents: Vec<FindingId>,
}

/// What the user reads when the lead's closing call is refused.
fn closing_refused() -> String {
    format!(
        "ReviewQ refused the lead's closing call because this run's workspace, settings or follow-up batch changed. Every saved finding and section is kept. Check the run, then ask the lead to call {} again.",
        Tool::SubmitReview.as_str()
    )
}
/// What the lead reads when its closing call is refused; the user reads `closing_refused`.
fn closing_refused_for_agent() -> String {
    format!(
        "ReviewQ could not submit this review because its workspace, repository access, settings or follow-up batch changed. Every saved finding and section is kept, and ReviewQ already shows the user why. Stop here and tell the user the review could not be submitted; do not call {} again until they have looked.",
        Tool::SubmitReview.as_str()
    )
}
/// What the lead reads when the records kept changing through every recompose.
fn kept_changing_for_agent() -> String {
    format!(
        "Findings or sections kept changing while ReviewQ composed the report, so nothing was published yet, and everything saved is kept. If subagents are still saving, wait for them to finish, then call {} again.",
        Tool::SubmitReview.as_str()
    )
}

/// Closes the run's review for the lead and publishes, from a snapshot read in one short
/// transaction and committed conditionally; nothing is held open while composing. A repeat of
/// an answered call returns its acknowledgement. Once every finding still open has a proposed
/// comment, a new call that repeats the lead's last closing call with nothing changed answers
/// that acknowledgement again, and a call that would only repeat the current version as an
/// update answers `unchanged` with that version; each publishes nothing but is stored as the
/// lead's accepted closing call, under the same conditional commit, so the next full review
/// starts after it. After a publish it builds the display index.
///
/// Fails with `InvalidFields` for anything the lead corrects in its turn: a missing verdict
/// or revision, `fullReview` or assessments that do not fit the open pass, a revision other
/// than the selected-thread batch's, a first version or full review without every required
/// note (`required`), an open finding with no proposed comment, findings a full review left
/// untouched, assessments that do not cover the batch, or text over 4 MiB. Every other
/// refusal is also one root field error worded for the agent: after recording
/// `closing_refused` when the run's workspace, settings or follow-up binding changed; for a
/// child or an unattributed call, which records nothing; and when the records kept changing
/// through three recomposes. Calls for different runs may run at once; a call that loses a
/// race on its own run recomposes.
pub async fn submit_review(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    input: reviewing::SubmitReview,
) -> Result<results::SubmitReceipt, Error> {
    let input = closing_call(input)?;
    let ack = close(reports, provider, caller, &input).await?;
    let summary = ack.summary;
    Ok(results::SubmitReceipt {
        receipt_id: ResourceId::new(ack.receipt.as_str()).map_err(|_| Error::Internal)?,
        sha256: ack.sha256,
        result: summary.result,
        new: summary.new,
        updated: summary.updated,
        retired: summary.retired,
        carried: u64::from(summary.carried),
        by_subagents: summary.by_subagents,
    })
}

/// `submit_review`'s closing call, without the tool's input and reply shapes.
async fn close(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    input: &ClosingCall,
) -> Result<SubmitReceipt, Error> {
    for _ in 0..=MAX_RECOMPOSES {
        let closing = match reports.closing_snapshot(provider, caller.clone()).await? {
            ClosingRead::Replayed(ack) => return Ok(ack),
            ClosingRead::Refused(refused) => {
                reports
                    .record_failure(FailureRecord {
                        run: refused.run,
                        pass: refused.pass,
                        kind: FailureKind::ClosingRefused,
                        reason: closing_refused(),
                        sequence: refused.sequence,
                        turn: refused.turn,
                    })
                    .await?;
                return Err(root(&closing_refused_for_agent()));
            }
            ClosingRead::Current(closing) => *closing,
        };
        // The comment check runs before the two answers without a version: settling may have
        // published a finding with no comment, and the user may have stopped withholding one
        // since the last closing call, and neither moves what those answers compare.
        let uncommented = uncommented_error(&closing.snapshot.findings);
        let answer = match uncommented {
            Some(_) => None,
            None => repeated(&closing, input).or_else(|| restates_current(&closing, input)),
        };
        let prepared = match answer {
            Some(answer) => answered(closing, answer),
            None => prepare_closing(closing, input, uncommented)?,
        };
        match reports.commit_publish(prepared.commit).await {
            Ok(PublishOutcome::Published(receipt)) => {
                // The version is readable without its index, so a failure here is ignored.
                let _ = reports.index_version(prepared.run, receipt.clone()).await;
                return Ok(SubmitReceipt {
                    receipt,
                    sha256: prepared.sha256,
                    summary: prepared.summary,
                });
            }
            Ok(PublishOutcome::Unchanged) => {
                return Ok(SubmitReceipt {
                    receipt: prepared.current.ok_or(Error::Internal)?,
                    sha256: prepared.sha256,
                    summary: prepared.summary,
                });
            }
            Ok(PublishOutcome::Stale) => {}
            Ok(PublishOutcome::Invalid(errors)) => return Err(Error::InvalidFields(errors)),
            Err(Error::Conflict) => {
                reports.record_failure(prepared.refusal).await?;
                return Err(root(&closing_refused_for_agent()));
            }
            Err(error) => return Err(error),
        }
    }
    Err(root(&kept_changing_for_agent()))
}

/// A closing call ready to commit, with what its acknowledgement and a refusal need.
struct PreparedClosing {
    commit: PublishCommit,
    run: RunId,
    /// The composed text's digest, or the current version's for an `unchanged` result.
    sha256: ReportHash,
    /// The current version, which an `unchanged` result names.
    current: Option<ReceiptId>,
    summary: ClosingSummary,
    /// What a refused commit records.
    refusal: FailureRecord,
}

/// The last closing call's acknowledgement when this call repeats it with nothing changed:
/// no record changed since, no pass opened, its version is still current, and the call
/// states nothing other than the current version's verdict, revision and kind or the
/// assessments that call closed with.
fn repeated(closing: &ClosingSnapshot, input: &ClosingCall) -> Option<Answer> {
    let last = closing.last_closing.as_ref()?;
    let snapshot = &closing.snapshot;
    let parent = snapshot.parent.as_ref()?;
    let unchanged = last.sequence == snapshot.guard.sequence
        && snapshot.pass.is_none()
        && snapshot.guard.head.as_ref() == Some(&last.ack.receipt);
    let restated = restates_version(&parent.summary, input)
        && (!input.full_review || parent.kind == VersionKind::FullReview)
        && (input.assessments.is_empty() || input.assessments == last.assessments);
    (unchanged && restated).then(|| Answer {
        ack: last.ack.clone(),
        assessments: last.assessments.clone(),
    })
}

/// The `unchanged` acknowledgement, naming the current version, for a closing call that would
/// publish an update identical to it: no pass is open, no record changed since the current
/// version, and the call asks for no full review and states no verdict or revision other than
/// the current version's. No version is written. A first version, a full review and a pass's
/// close always compose.
fn restates_current(closing: &ClosingSnapshot, input: &ClosingCall) -> Option<Answer> {
    let snapshot = &closing.snapshot;
    let parent = snapshot.parent.as_ref()?;
    let receipt = snapshot.guard.head.clone()?;
    let nothing_new = snapshot.pass.is_none()
        && !input.full_review
        && input.assessments.is_empty()
        && parent.sequence == snapshot.guard.sequence
        && restates_version(&parent.summary, input);
    nothing_new.then(|| Answer {
        ack: SubmitReceipt {
            receipt,
            sha256: parent.summary.reference.hash.clone(),
            summary: closing_summary(snapshot, ResultKind::Unchanged),
        },
        assessments: Vec::new(),
    })
}

/// `submit_review`'s input: `{sha}` is the exact commit and `{sha: null, reason}` an unknown
/// one. The protocol's validator already refused every other shape, so a missing reason is
/// `InvalidRequest`.
fn closing_call(input: reviewing::SubmitReview) -> Result<ClosingCall, Error> {
    Ok(ClosingCall {
        verdict: input.verdict.map(|verdict| match verdict {
            ClosingVerdict::Approve => Verdict::Approve,
            ClosingVerdict::RequestChanges => Verdict::RequestChanges,
            ClosingVerdict::Blocked => Verdict::Blocked,
        }),
        revision: input
            .revision
            .map(|revision| match revision.sha {
                Some(sha) => Ok(RevisionEvidence::Exact(sha)),
                None => given(revision.reason).map(RevisionEvidence::Unknown),
            })
            .transpose()?,
        full_review: input.full_review,
        assessments: input
            .assessments
            .into_iter()
            .map(|assessment| Assessment {
                discussion_id: assessment.discussion_id.as_str().to_owned(),
                conclusion: assessment.conclusion,
                reason: assessment.reason,
                finding_ids: assessment
                    .finding_ids
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                next_action: assessment.next_action,
            })
            .collect(),
    })
}

/// A closing call's answer without a new version, and the assessments its stored call keeps.
struct Answer {
    ack: SubmitReceipt,
    assessments: Vec<Assessment>,
}

/// `answer` as a closing commit that stores the call against the current version.
fn answered(closing: ClosingSnapshot, answer: Answer) -> PreparedClosing {
    let ClosingSnapshot {
        caller, snapshot, ..
    } = closing;
    let Answer { ack, assessments } = answer;
    prepared(
        caller,
        snapshot.guard,
        ack.summary,
        assessments,
        None,
        ack.sha256,
    )
}

/// Whether the call's verdict and revision, when given, equal the version's.
fn restates_version(summary: &ReportSummary, input: &ClosingCall) -> bool {
    input
        .verdict
        .is_none_or(|verdict| verdict == summary.verdict)
        && input
            .revision
            .as_ref()
            .is_none_or(|revision| *revision == parent_reviewed(summary))
}

/// Runs the closing checks, with `uncommented`, the comment error `close` already found, and
/// composes the version the call publishes, or decides that a selected-thread pass completes
/// `unchanged` without one.
fn prepare_closing(
    closing: ClosingSnapshot,
    input: &ClosingCall,
    uncommented: Option<FieldError>,
) -> Result<PreparedClosing, Error> {
    let ClosingSnapshot {
        caller, snapshot, ..
    } = closing;
    let facts = ClosingFacts {
        has_version: snapshot.parent.is_some(),
        pass: snapshot.pass.as_ref().map(|pass| pass.kind),
        verdict: input.verdict.is_some(),
        revision: input.revision.is_some(),
        full_review: input.full_review,
        assessments: !input.assessments.is_empty(),
    };
    // A call refused for its shape still hears about a missing comment, so a repeat of
    // assessments after their pass closed does not hide it.
    let kind = match closing_kind(facts) {
        Ok(kind) => kind,
        Err(errors) => {
            let errors = errors.into_iter().map(closing_error).chain(uncommented);
            return Err(Error::InvalidFields(errors.collect()));
        }
    };
    // The order matches the transport's sort by message, which decides what its cap keeps:
    // the notes error (`A full review…`) and the comment error (`Each finding…`) sort before
    // every untouched-finding error (`F-…`), so the cap never drops either.
    let errors: Vec<_> = match kind {
        VersionKind::FullReview => missing_notes_error(&snapshot)
            .into_iter()
            .chain(uncommented)
            .chain(untouched_errors(&snapshot))
            .collect(),
        VersionKind::SelectedThreads => uncommented
            .into_iter()
            .chain(revision_errors(&snapshot, input))
            .collect(),
        VersionKind::Update => uncommented.into_iter().collect(),
    };
    if !errors.is_empty() {
        return Err(Error::InvalidFields(errors));
    }
    let facts = match kind {
        VersionKind::FullReview => full_review_facts(&snapshot, input)?,
        VersionKind::SelectedThreads => selected_threads_facts(&snapshot, input)?,
        VersionKind::Update => update_facts(&snapshot, input.verdict, input.revision.clone())?,
    };
    let parent = snapshot.parent.as_ref();
    let unchanged = kind == VersionKind::SelectedThreads
        && parent.is_some_and(|parent| {
            parent.sequence == snapshot.guard.sequence && parent.summary.verdict == facts.verdict
        });
    let (result, version, sha256) = if unchanged {
        let hash = parent
            .map(|parent| parent.summary.reference.hash.clone())
            .ok_or(Error::Internal)?;
        (ResultKind::Unchanged, None, hash)
    } else {
        let version = new_version(&snapshot, facts)
            .map_err(|too_large| Error::InvalidFields(vec![too_large.field_error()]))?;
        let hash = version.composed.sha256.clone();
        (ResultKind::Final, Some(version), hash)
    };
    let summary = closing_summary(&snapshot, result);
    Ok(prepared(
        caller,
        snapshot.guard,
        summary,
        input.assessments.clone(),
        version,
        sha256,
    ))
}

/// The conditional commit of `caller`'s closing call on `guard`, with what its
/// acknowledgement and a refusal need.
fn prepared(
    caller: ToolCaller,
    guard: SnapshotGuard,
    summary: ClosingSummary,
    assessments: Vec<Assessment>,
    version: Option<NewVersion>,
    sha256: ReportHash,
) -> PreparedClosing {
    let run = caller.lead.run_id().clone();
    let refusal = FailureRecord {
        run: run.clone(),
        pass: guard.pass,
        kind: FailureKind::ClosingRefused,
        reason: closing_refused(),
        sequence: guard.sequence,
        turn: caller.turn.clone(),
    };
    let current = guard.head.clone();
    PreparedClosing {
        commit: PublishCommit {
            guard,
            kind: CommitKind::Closing(Box::new(ClosingCommit {
                call: caller,
                summary: summary.clone(),
                assessments,
                version,
            })),
        },
        run,
        sha256,
        current,
        summary,
        refusal,
    }
}

fn closing_error(error: ClosingError) -> FieldError {
    match error {
        ClosingError::FullReviewInSelectedThreads => FieldError::new(
            "/fullReview",
            "This pass checks selected threads, so it cannot close as a full review. Leave out fullReview.",
        ),
        ClosingError::AssessmentsWithoutSelectedThreads => FieldError::new(
            "/assessments",
            "No selected-thread check is open, so leave out assessments.",
        ),
        ClosingError::MissingVerdict => FieldError::new(
            "/verdict",
            "A full review, which includes the first version of a review, needs a verdict.",
        ),
        ClosingError::MissingRevision => FieldError::new(
            "/revision",
            "A full review, which includes the first version of a review, needs the reviewed revision: {\"sha\":\"<full SHA>\"}, or {\"sha\":null,\"reason\":\"…\"} when it is unknown.",
        ),
    }
}

/// A selected-thread pass reviews the frozen batch's checked SHA, so a stated revision must
/// be that SHA.
fn revision_errors(snapshot: &DraftSnapshot, input: &ClosingCall) -> Vec<FieldError> {
    let Some(batch) = snapshot.pass.as_ref().and_then(|pass| pass.batch.as_ref()) else {
        return Vec::new();
    };
    match &input.revision {
        Some(RevisionEvidence::Exact(sha)) if *sha == batch.checked_sha => Vec::new(),
        Some(_) => vec![FieldError::new(
            "/revision",
            format!(
                "This check covers {}. Leave out revision, or state that SHA.",
                batch.checked_sha
            ),
        )],
        None => Vec::new(),
    }
}

fn full_review_facts(snapshot: &DraftSnapshot, input: &ClosingCall) -> Result<VersionFacts, Error> {
    let reviewed = input.revision.clone().ok_or(Error::Internal)?;
    let exact = reviewed.exact().cloned();
    Ok(VersionFacts {
        kind: VersionKind::FullReview,
        verdict: input.verdict.ok_or(Error::Internal)?,
        coverage: Coverage::FullMr,
        coverage_source_sha: exact.clone(),
        coverage_target_sha: snapshot.cover.target_sha.clone(),
        full_mr_reviewed_sha: exact,
        reviewed,
        checked_at_ms: snapshot.cover.read_at_ms,
        new_attention: true,
    })
}

fn selected_threads_facts(
    snapshot: &DraftSnapshot,
    input: &ClosingCall,
) -> Result<VersionFacts, Error> {
    let parent = snapshot.parent.as_ref().ok_or(Error::Internal)?;
    let batch = snapshot
        .pass
        .as_ref()
        .and_then(|pass| pass.batch.as_ref())
        .ok_or(Error::Internal)?;
    Ok(VersionFacts {
        kind: VersionKind::SelectedThreads,
        verdict: input.verdict.unwrap_or(parent.summary.verdict),
        reviewed: RevisionEvidence::Exact(batch.checked_sha.clone()),
        coverage: Coverage::SelectedThreads,
        coverage_source_sha: Some(batch.checked_sha.clone()),
        coverage_target_sha: batch.target_sha.clone(),
        full_mr_reviewed_sha: parent.summary.full_mr_reviewed_sha.clone(),
        checked_at_ms: snapshot.cover.read_at_ms,
        new_attention: true,
    })
}

/// An update carries the parent's verdict, reviewed revision, checked time and coverage,
/// except a verdict or revision the closing call states. It takes a new attention identity
/// only when its active findings, their blocking values or its verdict differ from the
/// parent's.
pub(super) fn update_facts(
    snapshot: &DraftSnapshot,
    verdict: Option<Verdict>,
    revision: Option<RevisionEvidence>,
) -> Result<VersionFacts, Error> {
    let parent = snapshot.parent.as_ref().ok_or(Error::Internal)?;
    let summary = &parent.summary;
    let verdict = verdict.unwrap_or(summary.verdict);
    let (reviewed, checked_at_ms) = match revision {
        Some(revision) => (revision, snapshot.cover.read_at_ms),
        None => (parent_reviewed(summary), parent.checked_at_ms),
    };
    let findings_differ = snapshot.findings.iter().any(|finding| {
        match (finding.parent, finding.record.is_active()) {
            (None, active) => active,
            (Some(_), false) => true,
            (Some(parent), true) => parent.blocking != finding.record.fields.blocking,
        }
    });
    Ok(VersionFacts {
        kind: VersionKind::Update,
        verdict,
        reviewed,
        coverage: summary.coverage,
        coverage_source_sha: summary.coverage_source_sha.clone(),
        coverage_target_sha: summary.coverage_target_sha.clone(),
        full_mr_reviewed_sha: summary.full_mr_reviewed_sha.clone(),
        checked_at_ms,
        new_attention: findings_differ || verdict != summary.verdict,
    })
}

fn parent_reviewed(summary: &ReportSummary) -> RevisionEvidence {
    match (&summary.reviewed_sha, &summary.revision_reason) {
        (Some(sha), _) => RevisionEvidence::Exact(sha.clone()),
        (None, reason) => RevisionEvidence::Unknown(reason.clone().unwrap_or_default()),
    }
}

/// Composes the version and its changes, or refuses text over `MAX_COMPOSED_BYTES`.
pub(super) fn new_version(
    snapshot: &DraftSnapshot,
    facts: VersionFacts,
) -> Result<NewVersion, TooLarge> {
    let composed = compose::compose(&snapshot.cover, &facts, &snapshot.findings, &snapshot.notes);
    if composed.text.len() > MAX_COMPOSED_BYTES {
        return Err(TooLarge::of(snapshot, composed.text.len()));
    }
    let changes = ReportEdits {
        findings: snapshot
            .findings
            .iter()
            .filter_map(|finding| {
                let outcome = recorded_outcome(finding)?;
                Some(FindingEdit {
                    finding_id: finding.record.id.to_string(),
                    record_revision: finding.record.revision,
                    conclusion: outcome.conclusion,
                    reason: outcome.reason.clone(),
                    checked_sha: checked_revision(outcome, &facts.reviewed).cloned(),
                    discussion_ids: outcome.discussion_ids.clone(),
                })
            })
            .collect(),
    };
    Ok(NewVersion {
        facts,
        composed,
        changes,
    })
}

/// The acknowledgement's lists: each finding by its state against the parent version and the
/// findings subagents saved or changed.
fn closing_summary(snapshot: &DraftSnapshot, result: ResultKind) -> ClosingSummary {
    let mut summary = ClosingSummary {
        result,
        new: Vec::new(),
        updated: Vec::new(),
        retired: Vec::new(),
        carried: 0,
        by_subagents: Vec::new(),
    };
    for finding in &snapshot.findings {
        let id = finding.record.id;
        match state(finding) {
            Some(VersionState::New) => summary.new.push(id),
            Some(VersionState::Updated) => summary.updated.push(id),
            Some(VersionState::Retired) => summary.retired.push(id),
            Some(VersionState::Carried) => summary.carried += 1,
            None => {}
        }
        if finding.by_subagent {
            summary.by_subagents.push(id);
        }
    }
    summary
}

/// Composed text over `MAX_COMPOSED_BYTES`, with the largest records to shorten.
pub(super) struct TooLarge {
    bytes: usize,
    /// The largest records' names and sizes in bytes, largest first.
    largest: Vec<(String, usize)>,
}

impl TooLarge {
    fn of(snapshot: &DraftSnapshot, bytes: usize) -> Self {
        let findings = snapshot
            .findings
            .iter()
            .filter(|finding| finding.record.is_active())
            .map(|finding| {
                (
                    finding.record.id.to_string(),
                    finding.record.fields.text_bytes(),
                )
            });
        let notes = snapshot
            .notes
            .iter()
            .map(|note| (note.key.spoken_name(), note.body.len()));
        let mut largest: Vec<_> = findings.chain(notes).collect();
        largest.sort_by_key(|(_, bytes)| Reverse(*bytes));
        largest.truncate(NAMED_RECORDS);
        Self { bytes, largest }
    }

    fn field_error(&self) -> FieldError {
        FieldError::new("", self.to_string())
    }
}

impl Display for TooLarge {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        write!(
            output,
            "The report would be {} KiB, over the {} MiB limit. Shorten the largest records:",
            self.bytes.div_ceil(1024),
            MAX_COMPOSED_BYTES / (1024 * 1024)
        )?;
        for (index, (name, bytes)) in self.largest.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(output, "{separator}{name} ({} KiB)", bytes.div_ceil(1024))?;
        }
        output.write_str(".")
    }
}

/// The findings the version would show as open with no proposed comment, in ID order. The
/// user reads a submitted report to decide what to post, so each open finding carries the
/// comment it would post: a new one, or a reply in its thread. Saving a finding without one
/// stays allowed until then. A finding the user withheld from GitLab needs none.
pub(super) fn uncommented(findings: &[SnapshotFinding]) -> Vec<FindingId> {
    findings
        .iter()
        .filter(|finding| {
            let withheld = finding
                .disposition
                .as_ref()
                .is_some_and(|user| user.publication == Some(Publication::Withheld));
            finding.record.is_active()
                && finding.record.fields.proposed_comment.is_none()
                && !withheld
        })
        .map(|finding| finding.record.id)
        .collect()
}

/// One error for `uncommented`: what to do first, then the IDs alone, so a long list never
/// pushes the instruction out of view, and no authored title enters the sentence. The
/// transport sorts root errors by message before its cap, so the fixed opening sorts after
/// the missing-notes error (`A full review…`) and before every untouched-finding error
/// (`F-…`), and the cap never hides it.
pub(super) fn uncommented_error(findings: &[SnapshotFinding]) -> Option<FieldError> {
    let ids = uncommented(findings);
    let which = match ids.len() {
        0 => return None,
        1 => "the finding",
        _ => "each finding",
    };
    let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
    Some(FieldError::new(
        "",
        format!(
            "Each finding still open needs a proposed comment before the review is submitted. Please draft one for {which} listed at the end with {}: give id, expectedRevision and proposedComment, and replyToNote when the comment answers an existing GitLab comment. A comment must be concise and brief. Then call {} again. Everything already saved is kept. Still without one: {}.",
            Tool::SaveFinding.as_str(),
            Tool::SubmitReview.as_str(),
            ids.join(", "),
        ),
    ))
}

/// One error naming every required note a first version or a full review lacks. Only the
/// lead's closing call checks this. A required note cannot be removed once saved, so every
/// later version, an update or a selected-thread result, holds them as well.
pub(super) fn missing_notes_error(snapshot: &DraftSnapshot) -> Option<FieldError> {
    let missing = missing(snapshot.notes.iter().map(|note| note.key.section()));
    let names = named(&missing)?;
    let (verb, each) = if missing.len() == 1 {
        ("is", "it")
    } else {
        ("are", "each")
    };
    Some(FieldError::new(
        "",
        format!(
            "A full review, which includes the first version of a review, needs {names}, which {verb} not saved yet. Save {each} with {}, then call {} again. Everything already saved is kept.",
            Tool::SaveSection.as_str(),
            Tool::SubmitReview.as_str(),
        ),
    ))
}

/// One error per active finding of the current version that a full review neither changed
/// nor assessed, naming its ID and title.
pub(super) fn untouched_errors(snapshot: &DraftSnapshot) -> Vec<FieldError> {
    let parent_active: Vec<_> = snapshot
        .findings
        .iter()
        .filter(|finding| finding.parent.is_some())
        .map(|finding| finding.record.id)
        .collect();
    let touched: Vec<_> = snapshot
        .findings
        .iter()
        .filter(|finding| finding.touched)
        .map(|finding| finding.record.id)
        .collect();
    untouched_findings(&parent_active, &touched)
        .into_iter()
        .filter_map(|id| {
            snapshot
                .findings
                .iter()
                .find(|finding| finding.record.id == id)
        })
        .map(|finding| {
            FieldError::new(
                "",
                format!(
                    "{} \"{}\" is on the current version but this review neither changed it nor set its outcome. Set what became of it with {}, or change it with {}.",
                    finding.record.id,
                    finding.record.fields.title,
                    Tool::SetFindingOutcome.as_str(),
                    Tool::SaveFinding.as_str()
                ),
            )
        })
        .collect()
}
