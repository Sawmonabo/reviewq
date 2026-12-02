//! Review reports: what the reviewing tools save to a run's draft, the versions publishing
//! composes from it, and the reads, dispositions and display index of published versions.
//!
//! The protocol checks field shapes, sizes, one-line fields and titles. This module owns the
//! Markdown rules (`field_checks`), the per-run limits, caller binding, revisions, duplicates
//! and replay. Composing happens outside every transaction.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::reports::{
    Coverage, FindingBasisKind, FindingConclusion, FindingKind, Publication, ReportDeliveryState,
    Severity, Verdict,
};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{GitSha, ReceiptId, ReportHash, RunId, SubmissionId};
use reviewq_store::{Cache, CacheSpec, Schema};

pub use closing::{ClosingSummary, SubmitReceipt, SubmitReview, submit_review};
pub use compose::links::{MAX_TICKET_LINKS, ReportLinks, web_link};
pub use compose::{CardSpan, Composed, SectionSpan, Span};
pub(crate) use delivery_failures::unresolved_alerts;
pub use delivery_failures::{FailureRecord, ReportFailureState};
pub use display_index::{
    DISPLAY_INDEX_FORMAT, DisplayWindow, DisplayWindowPosition, DisplayWindowState,
    build_report_display_index,
};
pub use drawings::{DrawingOutput, MAX_DRAWING_BYTES};
pub use findings::{
    DraftFindingState, FindingAssessment, FindingFields, FindingInput, FindingOutcome,
    FindingPatch, FindingRecord, MAX_ACTIVE_FINDINGS, default_category, save_finding,
    set_finding_outcome,
};
pub use passes::{
    FrozenBatch, GateAnswer, GateRequest, HoldReceipt, OpenPass, PassId, ReadBack, gate,
    wait_for_user,
};
pub use publishing::{
    ClosingCommit, CommitKind, NewVersion, PublishCommit, PublishOutcome, VersionFacts,
};
pub use record_rows::RecordField;
pub use records::{
    Author, CallBinding, Caller, CallingAgent, DraftCursor, DraftEntries, DraftPage, DraftRead,
    DraftSelection, FindingLine, HookSession, HostSession, MAX_DRAFT_PAGE_BYTES, NoteLine,
    RecordReceipt, RecordWrite, Recorded, WriteRefusal, read_draft,
};
pub use revision::{FindingEdit, ReportEdits};
pub use sections::{MAX_EXTRA_NOTES, NoteKey, NoteRecord, NoteWrite, save_section};
pub use settling::{SettleCandidate, settle_due};
pub use snapshot::{
    ClosingRead, ClosingSnapshot, CoverFacts, DraftSnapshot, LastClosing, ParentFinding,
    ParentVersion, RefusedClosing, ReportAuthority, RevisionEvidence, SnapshotFinding,
    SnapshotGuard,
};
pub(crate) use versions::{authorize_feedback, authorize_run};

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::hosts::MessageBody;
use crate::{Core, Error};
use display_index::Builds;

mod artifacts;
mod closing;
mod compose;
pub(crate) mod delivery_failures;
mod display_index;
mod dispositions;
mod drawings;
mod field_checks;
pub(crate) mod findings;
pub mod passes;
pub(crate) mod publishing;
mod quotes;
pub(crate) mod record_rows;
mod records;
mod refusals;
pub mod reminder;
mod required;
mod revision;
pub mod rules;
pub(crate) mod sections;
mod settling;
pub(crate) mod snapshot;
#[cfg(test)]
mod tests;
pub(crate) mod tool_calls;
mod version_context;
pub(crate) mod versions;

/// The draft and published report tables, the passes and the tool calls. Read by other
/// features: see the opening comment of `tables.sql`.
pub(crate) const SCHEMA: Schema = Schema::new("reports", &[include_str!("reports/tables.sql")]);

/// The display index's side file.
pub(crate) const DISPLAY_CACHE: CacheSpec = CacheSpec {
    suffix: ".findings-display",
    application_id: 0x5256_4644,
    steps: &[include_str!("reports/display_tables.sql")],
    page_bytes: 4096,
    // Keep the database at or below 16 MiB.
    max_pages: 4096,
};

pub const MAX_REPORT_PAGE: u16 = 50;
pub const MAX_SECTION_SCALARS: u32 = 12_000;
/// Largest stored chunk of a report's text.
pub const CHUNK_BYTES: usize = 64 * 1024;

/// What reports does for a caller: the reviewing tools' and the routes' bodies, over the
/// running core.
#[derive(Clone, Copy)]
pub struct Reports<'a> {
    pub(crate) core: &'a Core,
}

impl Core {
    pub fn reports(&self) -> Reports<'_> {
        Reports { core: self }
    }
}

/// Kept for the life of `Core`: the display index's two build slots, which hold its one
/// side database.
pub(crate) struct State {
    builds: Arc<Builds>,
}

impl State {
    pub(crate) fn new(cache: Cache) -> Self {
        Self {
            builds: Arc::new(Builds::new(cache)),
        }
    }
}

/// The lead's conclusion on one selected discussion of a follow-up batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assessment {
    pub discussion_id: String,
    pub conclusion: FindingConclusion,
    pub reason: String,
    pub finding_ids: Vec<String>,
    pub next_action: reviewq_protocol::api::followups::NextAction,
}

/// Counts lines and the longest line, in bytes without a line's trailing CR, as text is
/// appended.
#[derive(Default)]
pub(crate) struct LineStats {
    line: u64,
    lines: u64,
    max: u64,
    last_cr: bool,
}

impl LineStats {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                self.max = self
                    .max
                    .max(self.line.saturating_sub(u64::from(self.last_cr)));
                self.lines += 1;
                self.line = 0;
            } else {
                self.line += 1;
            }
            self.last_cr = byte == b'\r';
        }
    }

    /// The line count and the longest line's length.
    pub(crate) fn finish(self) -> (u64, u64) {
        (
            self.lines + u64::from(self.line > 0),
            self.max.max(self.line),
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactStats {
    pub byte_length: u64,
    pub total_code_points: u64,
    pub line_count: u64,
    pub max_line_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportReference {
    pub receipt_id: ReceiptId,
    pub hash: ReportHash,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportSummary {
    pub reference: ReportReference,
    pub parent_receipt_id: Option<ReceiptId>,
    pub attention_receipt_id: ReceiptId,
    pub reviewed_sha: Option<GitSha>,
    pub revision_reason: Option<String>,
    pub full_mr_reviewed_sha: Option<GitSha>,
    pub coverage: Coverage,
    pub coverage_source_sha: Option<GitSha>,
    pub coverage_target_sha: Option<GitSha>,
    pub verdict: Verdict,
    pub finding_count: u64,
    pub change_count: u64,
    pub published_at_ms: i64,
    pub stats: ArtifactStats,
}

pub struct ReportDelivery {
    pub receipt_id: Option<ReceiptId>,
    pub state: ReportDeliveryState,
    pub reason: Option<String>,
}

pub struct ReportView {
    pub report: Option<ReportSummary>,
    pub delivery: Option<ReportDelivery>,
    pub markdown: Option<String>,
}

#[derive(Clone)]
pub struct ReportPosition {
    pub published_at_ms: i64,
    pub receipt_id: ReceiptId,
}

pub struct ReportHistory {
    pub items: Vec<ReportSummary>,
    pub next: Option<ReportPosition>,
    pub current_receipt_id: Option<ReceiptId>,
    pub delivery: Option<ReportDelivery>,
}

pub struct ReportSection {
    pub report: ReportReference,
    pub text: String,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub total_code_points: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Collection {
    #[default]
    Dispositions,
    Findings,
    Changes,
    Sections,
}

#[derive(Clone)]
pub enum ContextKey {
    Identity(String),
    Offset(u64),
}

pub struct ContextPosition {
    pub report: ReportReference,
    pub disposition_version: Revision,
    pub key: ContextKey,
}

pub struct ContextRequest {
    pub receipt: Option<ReceiptId>,
    pub collection: Collection,
    /// Which findings a `Findings` read returns; other collections ignore it.
    pub findings: FindingSelection,
    pub after: Option<ContextPosition>,
    pub limit: u16,
}

/// Which findings of a version a `Findings` read returns, and how much of each.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FindingSelection {
    pub state: FindingState,
    pub kind: Option<FindingKind>,
    /// Whether each finding carries its issue, proposed comment and the note that comment
    /// replies to. The Findings panel leaves them out, as it shows them from the report text.
    pub full_text: bool,
}

/// A finding's place in one version, from what the version records. `Open`: the version shows
/// it. `Retired`: the version records an outcome that retires a finding its parent showed. A
/// finding retired by an earlier version is in neither set.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FindingState {
    #[default]
    Open,
    Retired,
    All,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceRange {
    pub offset: u64,
    pub length: u64,
    pub hash: ReportHash,
}

/// A file a finding points at, with an optional 1-based line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingLocation {
    pub path: String,
    pub line: Option<u32>,
}

/// What the agent confirmed (`Observed`) or could not verify (`Gap`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingBasis {
    pub kind: FindingBasisKind,
    pub text: String,
}

/// A finding record's fields as a card shows them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingDetails {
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

/// A finding's fields at the record revision a version published. The Findings panel shows
/// all but `issue`, `proposed_comment` and `reply_to_note` beside its title and badges, and
/// reads the rest in the report text at the descriptor's `source`; a full-text read fills
/// those three as well.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingPreview {
    pub kind: FindingKind,
    pub locations: Vec<FindingLocation>,
    pub consequence: String,
    pub evidence: FindingBasis,
    pub issue: Option<String>,
    pub proposed_comment: Option<String>,
    pub reply_to_note: Option<String>,
}

/// The outcome a version records for one of its findings.
#[derive(Clone)]
pub struct FindingChange {
    pub conclusion: FindingConclusion,
    pub reason: String,
    pub checked_sha: Option<GitSha>,
}

#[derive(Clone)]
pub struct FindingDisposition {
    pub blocking: Option<bool>,
    pub publication: Option<Publication>,
    pub reason: String,
}

#[derive(Clone)]
pub enum Descriptor {
    Finding {
        id: String,
        title: String,
        severity: Severity,
        blocking: bool,
        /// The card's range in this version's text; `None` for a retired finding, whose card
        /// is in the parent version.
        source: Option<SourceRange>,
        details: Option<Box<FindingPreview>>,
        disposition: Option<Box<FindingDisposition>>,
        retired: bool,
        outcome: Option<Box<FindingChange>>,
    },
    Change {
        id: String,
        conclusion: FindingConclusion,
        reason: String,
        checked_sha: Option<GitSha>,
        discussion_ids: Vec<String>,
    },
    Disposition {
        id: String,
        blocking: Option<bool>,
        publication: Option<Publication>,
        reason: String,
    },
    Section {
        title: String,
        source: SourceRange,
        cursor_offset: u64,
    },
}

impl Descriptor {
    pub fn key(&self) -> ContextKey {
        match self {
            Self::Finding { id, .. } | Self::Change { id, .. } | Self::Disposition { id, .. } => {
                ContextKey::Identity(id.clone())
            }
            Self::Section { cursor_offset, .. } => ContextKey::Offset(*cursor_offset),
        }
    }
}

pub struct ReportContext {
    pub report: Option<ReportReference>,
    pub disposition_version: Revision,
    pub items: Vec<Descriptor>,
    pub next: Option<ContextPosition>,
}

pub enum QuoteResolution {
    Missing,
    Ambiguous,
    Unique { offset: u64, length: u64 },
}

pub struct ReportSourceRange {
    pub markdown: String,
    pub scalar_start: u64,
}

pub trait ReportStore: Send + Sync {
    fn read_report(
        &self,
        actor: Actor,
        run: RunId,
        receipt: Option<ReceiptId>,
        markdown: bool,
    ) -> BoxFuture<'_, Result<Snapshot<ReportView>, Error>>;
    fn read_report_window(
        &self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        position: DisplayWindowPosition,
    ) -> BoxFuture<'_, Result<Snapshot<DisplayWindow>, Error>>;
    fn resolve_report_quote(
        &self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        text: MessageBody,
    ) -> BoxFuture<'_, Result<Snapshot<QuoteResolution>, Error>>;
    fn read_report_history(
        &self,
        actor: Actor,
        run: RunId,
        after: Option<ReportPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ReportHistory>, Error>>;
    fn read_report_context(
        &self,
        actor: Actor,
        run: RunId,
        request: ContextRequest,
    ) -> BoxFuture<'_, Result<Snapshot<ReportContext>, Error>>;
    fn read_report_section(
        &self,
        actor: Actor,
        run: RunId,
        receipt: Option<ReceiptId>,
        offset: u64,
        characters: u32,
    ) -> BoxFuture<'_, Result<Snapshot<ReportSection>, Error>>;
    fn read_report_bytes(
        &self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        bytes: std::ops::Range<u64>,
    ) -> BoxFuture<'_, Result<Snapshot<ReportSourceRange>, Error>>;
    fn read_report_chunk(
        &self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        ordinal: u64,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, Error>>;
}

#[derive(Clone)]
pub struct DispositionEdit {
    pub run: RunId,
    pub receipt: ReceiptId,
    pub expected_revision: Revision,
    pub finding_id: String,
    pub submission: SubmissionId,
    pub blocking: Option<bool>,
    pub publication: Option<Publication>,
    pub reason: String,
}

pub struct DispositionReceipt {
    pub receipt_id: ReceiptId,
    pub disposition_version: Revision,
    pub finding: Descriptor,
}

pub struct ViewedReport {
    pub run: RunId,
    pub receipt: ReceiptId,
    pub submission: SubmissionId,
    pub rendered_batch_id: Option<String>,
}

pub struct ViewReceipt {
    pub receipt_id: ReceiptId,
    pub previous_receipt_id: Option<ReceiptId>,
    pub rendered_batch_id: Option<String>,
}

pub trait ReportMutationStore: Send + Sync {
    fn set_disposition(
        &self,
        actor: Actor,
        edit: DispositionEdit,
    ) -> BoxFuture<'_, Result<Snapshot<DispositionReceipt>, Error>>;
    fn mark_report_viewed(
        &self,
        actor: Actor,
        view: ViewedReport,
    ) -> BoxFuture<'_, Result<Snapshot<ViewReceipt>, Error>>;
}

pub async fn send_feedback(
    store: &(impl crate::hosts::LeadStore + crate::queue::QueueStore + ?Sized),
    actor: Actor,
    run: RunId,
    submission_id: SubmissionId,
    text: crate::hosts::MessageBody,
    reference: crate::hosts::ReportRef,
) -> Result<Snapshot<crate::hosts::DeliveryReceipt>, Error> {
    use crate::hosts::SubmitMessage;

    let target = store
        .read_run(actor.clone(), run, None, 1)
        .await?
        .value
        .lead;
    store
        .admit_message(
            actor,
            SubmitMessage::user_input(target, submission_id, text, Some(reference)),
        )
        .await
}

/// What reports raises in the notification list.
pub(crate) enum ReportNotice {
    /// The lead waits for the user; held by the pass hold the occurrence names.
    NeedsInput,
    /// A version that needs the user's attention.
    Ready,
    /// An unchanged batch result, by its batch.
    FollowupReady(String),
    /// A report that could not be published.
    Failed,
}

impl ReportNotice {
    pub(crate) fn kind(&self) -> reviewq_protocol::api::notifications::NotificationKind {
        use reviewq_protocol::api::notifications::NotificationKind;
        match self {
            Self::NeedsInput => NotificationKind::AgentQuestion,
            Self::Ready => NotificationKind::ReportReady,
            Self::FollowupReady(_) => NotificationKind::FollowupReady,
            Self::Failed => NotificationKind::ReportFailed,
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::NeedsInput => "Review needs input",
            Self::Ready => "Report ready",
            Self::FollowupReady(_) => "Review follow-up ready",
            Self::Failed => "Report could not be published",
        }
    }

    /// The notice's occurrence: `receipt` (the version's receipt, or the hold), the batch's
    /// own for a follow-up, and a new one for each failure.
    pub(crate) fn occurrence(&self, receipt: &str) -> String {
        match self {
            Self::NeedsInput | Self::Ready => receipt.to_owned(),
            Self::FollowupReady(batch) => format!("followup:{batch}"),
            Self::Failed => uuid::Uuid::new_v4().to_string(),
        }
    }
}

/// `name` with its first letter in upper case, to start a sentence.
pub(crate) fn capitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Appends authored `value` as one quoted value on one line, so it reads as data: cut to
/// `max_chars` with an ellipsis, each line break or control character written as a space, and
/// each `"` and `\` escaped.
pub(crate) fn push_quoted(text: &mut String, value: &str, max_chars: usize) {
    let cut = value.chars().count() > max_chars;
    let kept = if cut { max_chars - 1 } else { max_chars };
    text.push('"');
    for character in value.chars().take(kept) {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            text.push(' ');
            continue;
        }
        if matches!(character, '"' | '\\') {
            text.push('\\');
        }
        text.push(character);
    }
    if cut {
        text.push('…');
    }
    text.push('"');
}
