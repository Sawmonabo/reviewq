//! Browser projections for published report versions, and the value lists a report, its
//! passes and its versions use.

use serde::Serialize;

use crate::api::followups::NextAction;
use crate::api::reports::table::PreparedTable;
use crate::ids::PageCursor;
use crate::ids::SubmissionId;
use crate::ids::numbers::{Revision, SafeCount};
use crate::ids::{DiscussionId, FindingId, GitSha, ReportHash, ResourceId};
use crate::labelled;
use crate::message_text::MessageText;
use crate::reply::Page;
use crate::timestamp::Timestamp;

pub mod table;

/// Longest location path, in characters.
pub(crate) const MAX_PATH_CHARS: usize = 512;
/// Longest issue, consequence, evidence text or proposed comment: 8 KiB of UTF-8. The schema
/// states the same number as its character maximum.
pub(crate) const MAX_FINDING_TEXT_BYTES: usize = 8 * 1024;
/// Longest outcome or assessment reason, in characters.
pub(crate) const MAX_REASON_CHARS: usize = 1024;
/// Most finding IDs one assessment names.
pub(crate) const MAX_ASSESSMENT_FINDING_IDS: usize = 100;

labelled!(Verdict {
    Approve => "approve",
    RequestChanges => "request_changes",
    Blocked => "blocked",
    NotSpecified => "not_specified",
});

labelled!(Coverage {
    FullMr => "full_mr",
    SelectedThreads => "selected_threads",
});

labelled!(ReportDeliveryState {
    Failed => "failed",
    Saved => "saved",
});

labelled!(Publication {
    Withheld => "withheld",
    Authorized => "authorized",
    Published => "published",
});

labelled!(FindingConclusion {
    Fixed => "fixed",
    ClarifiedWithdrawn => "clarified_withdrawn",
    Superseded => "superseded",
    PartlyAddressed => "partly_addressed",
    StillPresent => "still_present",
    Unverified => "unverified",
});

impl FindingConclusion {
    /// Whether this conclusion takes the finding off the active set: fixed, withdrawn or
    /// superseded.
    pub fn retires_finding(self) -> bool {
        matches!(
            self,
            Self::Fixed | Self::ClarifiedWithdrawn | Self::Superseded
        )
    }
}

labelled!(OffsetUnit {
    UnicodeCodepoints => "unicode_codepoints",
});

labelled!(FindingKind {
    Functional => "functional",
    Quality => "quality",
});

labelled!(FindingBasisKind {
    Observed => "observed",
    Gap => "gap",
});

labelled!(
    /// A finding's severity, most severe first.
    Severity {
        P0 => "P0",
        P1 => "P1",
        P2 => "P2",
        P3 => "P3",
    }
);

labelled!(
    /// A section of the report, which `save_section` writes.
    // A note is the stored text of one section: `NoteSection` names it and `report_draft_sections` keeps it.
    NoteSection {
        Title => "title",
        Summary => "summary",
        Rationale => "rationale",
        Flow => "flow",
        Changes => "changes",
        Threads => "threads",
        Questions => "questions",
        Verification => "verification",
        Publication => "publication",
        Extra => "extra",
    }
);

// A stored version can also read `not_specified`: a version that states no verdict, whose report
// leaves the verdict line out. A first version or a full review always states one of these
// three. An update or a selected-thread check that states none carries its parent's verdict,
// `not_specified` included, so a call never states that value itself and the schema offers no
// other.
labelled!(
    /// The verdict of the review.
    ClosingVerdict {
        Approve => "approve",
        RequestChanges => "request_changes",
        Blocked => "blocked",
    }
);

labelled!(TableColumn {
    Default => "default",
    Left => "left",
    Center => "center",
    Right => "right",
});

labelled!(
    /// The kind of review pass a run has open.
    PassKind {
        /// Started from ReviewQ, or opened by the first record of a run with no version.
        FullReview => "full_review",
        /// Opened by a delivered selected-thread batch.
        SelectedThreads => "selected_threads",
    }
);

labelled!(
    /// Where a pass stands. A run has at most one pass that is not `Closed`.
    PassState {
        /// The lead owes a closing call at the end of each of its turns.
        Open => "open",
        /// `wait_for_user` paused the pass. It waits on the user until the lead's next turn
        /// starts, and is open again from then.
        Waiting => "waiting",
        /// Closed by a publish, or ended by a successor batch or by archiving the run.
        Closed => "closed",
    }
);

labelled!(
    /// The continuity a published version establishes.
    VersionKind {
        /// A new complete-MR baseline at the stated reviewed revision.
        FullReview => "full_review",
        /// The result of one selected-thread batch, at the batch's checked SHA.
        SelectedThreads => "selected_threads",
        /// Records changed with no pass open. Carries the parent's verdict, revision and
        /// coverage unless the closing call states new ones.
        Update => "update",
    }
);

labelled!(
    /// How a finding of a version relates to the parent version.
    VersionState {
        /// Active, and the parent version lacks it.
        New => "new",
        /// On the parent, still active, at a newer revision.
        Updated => "updated",
        /// On the parent, now with a retiring outcome. It leaves the active set.
        Retired => "retired",
        /// On the parent at the same revision.
        Carried => "carried",
    }
);

labelled!(
    /// A delivery failure, recorded once per run, pass and kind.
    FailureKind {
        /// The lead's turn ended with an open pass that was not waiting on the user.
        UnfinishedReview => "unfinished_review",
        /// `submit_review` was refused because the run's lead, workspace, settings authority
        /// or follow-up binding changed.
        ClosingRefused => "closing_refused",
        /// An update owed with no pass open could not be published.
        UpdateFailed => "update_failed",
    }
);

labelled!(
    /// Who made a reviewing tool call, as the store attributed it.
    CallerRole {
        /// The run's registered lead itself: a Claude call without a subagent ID, or a Codex
        /// call from the lead's own thread.
        Lead => "lead",
        /// A Claude subagent of the lead, or a Codex thread that descends from the lead.
        Child => "child",
    }
);

/// A file a finding points at, with an optional 1-based line.
#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct FindingLocation {
    #[schemars(length(min = 1, max = MAX_PATH_CHARS))]
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 4294967295_u32))]
    pub line: Option<u32>,
}

/// What the agent confirmed (`observed`) or could not verify (`gap`).
#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct FindingBasis {
    pub kind: FindingBasisKind,
    #[schemars(length(min = 1, max = MAX_FINDING_TEXT_BYTES))]
    pub text: String,
}

/// The reviewed revision: `{sha}` with the exact full SHA, or `{sha: null, reason}` when it is
/// unknown.
#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ReportRevision {
    /// The full SHA of the reviewed commit, or null when it is unknown.
    #[schemars(required, schema_with = "crate::ids::nullable_git_sha_schema")]
    pub sha: Option<GitSha>,
    /// Why the reviewed commit is unknown. Only with a null sha.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = MAX_REASON_CHARS))]
    pub reason: Option<String>,
}

/// The lead's conclusion on one selected discussion of a follow-up batch.
#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct DiscussionAssessment {
    pub discussion_id: DiscussionId,
    pub conclusion: FindingConclusion,
    #[schemars(length(min = 1, max = MAX_REASON_CHARS))]
    pub reason: String,
    #[schemars(length(max = MAX_ASSESSMENT_FINDING_IDS))]
    pub finding_ids: Vec<FindingId>,
    pub next_action: NextAction,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ArtifactStats {
    pub byte_length: SafeCount,
    pub total_code_points: SafeCount,
    pub line_count: SafeCount,
    pub max_line_bytes: SafeCount,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportReference {
    pub receipt_id: ResourceId,
    pub sha256: ReportHash,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportSummary {
    #[serde(flatten)]
    pub reference: ReportReference,
    pub parent_receipt_id: Option<ResourceId>,
    pub attention_receipt_id: ResourceId,
    pub reviewed_sha: Option<GitSha>,
    pub revision_reason: Option<String>,
    pub full_mr_reviewed_sha: Option<GitSha>,
    pub coverage: Coverage,
    pub coverage_source_sha: Option<GitSha>,
    pub coverage_target_sha: Option<GitSha>,
    pub verdict: Verdict,
    pub finding_count: SafeCount,
    pub change_count: SafeCount,
    pub published_at: Timestamp,
    #[serde(flatten)]
    pub stats: ArtifactStats,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportDelivery {
    pub receipt_id: Option<ResourceId>,
    pub state: ReportDeliveryState,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportView {
    pub report: Option<ReportSummary>,
    pub delivery: Option<ReportDelivery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<DocumentDisplay>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DrawingHint {
    pub reference: PageCursor,
    pub source_sha256: ReportHash,
    pub recipe: String,
    pub font: ReportHash,
}

/// Optional derivatives of the accompanying verified Markdown.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DocumentDisplay {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 8))]
    pub drawings: Vec<DrawingHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<PreparedTable>,
}

labelled!(DisplayBlockKind {
    Paragraph => "paragraph",
    Heading => "heading",
    BlockQuote => "block_quote",
    Code => "code",
    List => "list",
    Rule => "rule",
    Table => "table",
});
labelled!(DisplayFallback {
    DocumentBudget => "document_budget",
    ParserBudget => "parser_budget",
    DocumentContext => "document_context",
    LayoutBudget => "layout_budget",
    UnsupportedSource => "unsupported_source",
    InvalidBoundary => "invalid_boundary",
    ParserFailed => "parser_failed",
    CacheUnavailable => "cache_unavailable",
});

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DisplayBlock {
    pub byte_start: SafeCount,
    pub byte_end: SafeCount,
    pub scalar_start: SafeCount,
    pub utf16_start: SafeCount,
    pub kind: DisplayBlockKind,
    pub heading_level: Option<SafeCount>,
    pub markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<DocumentDisplay>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DisplayLayoutBlock {
    pub byte_start: SafeCount,
    pub byte_end: SafeCount,
    pub scalar_start: SafeCount,
    pub utf16_start: SafeCount,
    pub kind: DisplayBlockKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<SafeCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_markdown: Option<String>,
    /// On a finding card's card line or Location field in a report: its leading Markdown,
    /// the whole card line, or the field through its first location.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_markdown: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DisplayLayout {
    pub byte_length: SafeCount,
    pub scalar_length: SafeCount,
    pub utf16_length: SafeCount,
    #[schemars(length(min = 1, max = 512))]
    pub blocks: Vec<DisplayLayoutBlock>,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum DisplayResult {
    Ready {
        total_blocks: SafeCount,
        #[schemars(length(min = 1, max = 32))]
        blocks: Vec<DisplayBlock>,
        previous_cursor: Option<PageCursor>,
        next_cursor: Option<PageCursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        layout: Option<DisplayLayout>,
    },
    Building,
    Fallback {
        reason: DisplayFallback,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportWindow {
    pub report: ReportSummary,
    pub index_format: SafeCount,
    pub result: DisplayResult,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportHistory<I = ReportSummary> {
    #[serde(flatten)]
    pub page: Page<I>,
    pub current_receipt_id: Option<ResourceId>,
    pub delivery: Option<ReportDelivery>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportSection {
    #[serde(flatten)]
    pub report: ReportReference,
    pub text: String,
    pub offset: SafeCount,
    pub next_offset: Option<SafeCount>,
    pub total_code_points: SafeCount,
    pub offset_unit: OffsetUnit,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SourceRange {
    pub offset: SafeCount,
    pub length: SafeCount,
    pub sha256: ReportHash,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum Descriptor {
    Finding {
        finding_id: String,
        title: String,
        severity: Severity,
        blocking: bool,
        source: SourceRange,
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<Box<FindingDetails>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        disposition: Option<Box<FindingDisposition>>,
    },
    Change {
        finding_id: String,
        conclusion: FindingConclusion,
        reason: String,
        checked_sha: Option<GitSha>,
        discussion_ids: Vec<ResourceId>,
    },
    Disposition {
        finding_id: String,
        blocking: Option<bool>,
        publication: Option<Publication>,
        reason: String,
    },
    Section {
        title: String,
        source: SourceRange,
    },
}

/// What a finding card in the Findings panel shows beside its title and badges. The rest of
/// the finding is in the report text at the descriptor's `source`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FindingDetails {
    pub locations: Vec<FindingLocation>,
    pub consequence: String,
    pub evidence: FindingBasis,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct FindingDisposition {
    pub blocking: Option<bool>,
    pub publication: Option<Publication>,
    pub reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportContext<I = Descriptor> {
    pub base_report: Option<ReportReference>,
    pub user_disposition_version: Revision,
    #[serde(flatten)]
    pub page: Page<I>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct DispositionPatch {
    pub blocking: Option<bool>,
    pub publication: Option<Publication>,
    pub reason: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct DispositionRequest {
    pub submission_id: SubmissionId,
    pub expected_version: Revision,
    pub receipt_id: ResourceId,
    pub finding_id: FindingId,
    pub disposition: DispositionPatch,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DispositionReceipt {
    pub receipt_id: ResourceId,
    pub user_disposition_version: Revision,
    pub finding: Descriptor,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ViewedRequest {
    pub submission_id: SubmissionId,
    pub receipt_id: ResourceId,
    pub rendered_batch_id: Option<ResourceId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ViewedReceipt {
    pub receipt_id: ResourceId,
    pub previous_receipt_id: Option<ResourceId>,
    pub rendered_batch_id: Option<ResourceId>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct QuoteRef {
    pub offset: SafeCount,
    pub length: SafeCount,
    pub unit: OffsetUnit,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct QuoteResolveRequest {
    pub sha256: ReportHash,
    pub text: MessageText,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum QuoteResolution {
    Missing,
    Ambiguous,
    Unique {
        offset: SafeCount,
        length: SafeCount,
        unit: OffsetUnit,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ResolvedQuote {
    pub receipt_id: ResourceId,
    pub sha256: ReportHash,
    pub result: QuoteResolution,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct FeedbackReference {
    pub receipt_id: ResourceId,
    pub report_hash: ReportHash,
    #[serde(default)]
    pub quote: String,
    pub quote_ref: Option<QuoteRef>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct FeedbackRequest {
    pub submission_id: SubmissionId,
    pub receipt_id: ResourceId,
    pub report_hash: ReportHash,
    pub quote: String,
    pub quote_ref: Option<QuoteRef>,
    pub text: MessageText,
}
