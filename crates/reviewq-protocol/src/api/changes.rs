//! Revision-bound patch metadata. The raw patch keeps its own HTTP representation.

use serde::Serialize;

use crate::ids::numbers::{Revision, SafeCount};
use crate::ids::provider::UpstreamIdDto;
use crate::ids::{FileId, GitSha, PageCursor, PatchETag, PatchRevision, ReviewId};
use crate::labelled;
use crate::reply::{Page, Success};
use crate::timestamp::Timestamp;

pub mod approvals;
pub mod notes;
pub mod source;

labelled!(
    NoteKind {
        Inline => "inline",
        General => "general",
        Outdated => "outdated",
        Draft => "draft",
    }
);

labelled!(
    ApprovalWarning {
        ApprovalsUnavailable => "approvals_unavailable",
        RulesUnavailable => "rules_unavailable",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchFileIndex {
    pub revision: PatchRevision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<Revision>,
    pub base_sha: GitSha,
    pub start_sha: GitSha,
    pub head_sha: GitSha,
    pub page_number: SafeCount,
    pub previous_cursor: Option<PageCursor>,
    #[serde(flatten)]
    pub page: Page<PatchFile>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SelectedPatch {
    pub file: PatchFile,
    pub ordinal: SafeCount,
    pub settings_revision: Revision,
    pub previous_cursor: Option<PageCursor>,
    pub next_cursor: Option<PageCursor>,
    /// Exact original UTF-8 when the selected complete patch fits the inline limit.
    #[schemars(length(max = 131072))]
    pub text: Option<String>,
}

pub type SelectedPatchResponse = Success<SelectedPatch>;

pub type PatchFileIndexResponse = Success<PatchFileIndex>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CurrentPatchRevision {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<Revision>,
}

pub type CurrentPatchRevisionResponse = Success<CurrentPatchRevision>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchPaths {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub partial: bool,
    #[serde(flatten)]
    pub page: Page<PatchPath>,
}

pub type PatchPathsResponse = Success<PatchPaths>;

pub type PatchSearchResponse = Success<PatchSearch>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchSearch {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub coverage: PatchSearchCoverage,
    #[serde(flatten)]
    pub page: Page<PatchSearchMatch>,
}

labelled!(
    PatchSearchCoverage {
        Reading => "reading",
        Complete => "complete",
        Limited => "limited",
    }
);

labelled!(
    PatchSide {
        Old => "old",
        New => "new",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchSearchMatch {
    pub file_id: FileId,
    #[serde(rename = "patchETag")]
    pub patch_etag: PatchETag,
    #[schemars(length(max = 4096))]
    pub old_path: String,
    #[schemars(length(max = 4096))]
    pub new_path: String,
    pub side: PatchSide,
    pub line: SafeCount,
    pub hunk: SafeCount,
    pub source_start: SafeCount,
    pub source_end: SafeCount,
    #[schemars(length(max = 448))]
    pub snippet: String,
    pub highlight_start: SafeCount,
    pub highlight_end: SafeCount,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchPath {
    pub old_path: String,
    pub new_path: String,
    /// A lookup hint accepted by the checked patch index, not a verified patch address.
    pub lookup_key: FileId,
}

/// One immutable address even when another revision serves identical bytes.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchFile {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub file_id: FileId,
    pub old_path: String,
    pub new_path: String,
    pub renamed: bool,
    pub created: bool,
    pub deleted: bool,
    pub availability: PatchAvailability,
    pub byte_length: Option<SafeCount>,
    pub line_count: Option<SafeCount>,
    pub max_line_bytes: Option<SafeCount>,
    pub additions: Option<SafeCount>,
    pub deletions: Option<SafeCount>,
    #[serde(rename = "patchETag")]
    pub patch_etag: Option<PatchETag>,
    /// Whole original text from this same verified file-page response.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 131072))]
    pub preview: Option<String>,
}

labelled!(
    PatchAvailability {
        Complete => "complete",
        Incomplete => "incomplete",
        Binary => "binary",
        ProviderLimited => "provider_limited",
        Missing => "missing",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussions {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub page_number: SafeCount,
    pub previous_cursor: Option<PageCursor>,
    #[serde(flatten)]
    pub page: Page<PatchDiscussion>,
    /// Optional searchable plain text from notes in this same response.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64))]
    pub text_projections: Option<Vec<PatchDiscussionText>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussionText {
    #[schemars(length(max = 20))]
    pub note_id: String,
    #[schemars(length(max = 32768))]
    pub text: String,
}

pub type PatchDiscussionsResponse = Success<PatchDiscussions>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussion {
    pub discussion_id: String,
    pub anchor: Option<PatchDiscussionAnchor>,
    pub outdated: bool,
    pub web_url: String,
    pub our_participation: bool,
    pub resolution: DiscussionResolution,
    pub notes: Vec<PatchDiscussionNote>,
}

labelled!(
    DiscussionResolution {
        Open => "open",
        Resolved => "resolved",
        Comment => "comment",
        Unknown => "unknown",
    }
);

impl DiscussionResolution {
    /// The resolution of a discussion from each note's `resolvable` and `resolved` flags: open
    /// when any resolvable note is unresolved, unknown when a flag is missing.
    pub fn from_notes(notes: impl IntoIterator<Item = (Option<bool>, Option<bool>)>) -> Self {
        let mut saw_resolved = false;
        let mut saw_comment = false;
        let mut uncertain = false;
        for (resolvable, resolved) in notes {
            match (resolvable, resolved) {
                (Some(true), Some(false)) => return Self::Open,
                (Some(true), Some(true)) => saw_resolved = true,
                (Some(false), _) => saw_comment = true,
                _ => uncertain = true,
            }
        }
        if uncertain {
            Self::Unknown
        } else if saw_resolved {
            Self::Resolved
        } else if saw_comment {
            Self::Comment
        } else {
            Self::Unknown
        }
    }

    /// GitLab's `resolved` flag for this resolution, or `None` when it has none.
    pub fn resolved(self) -> Option<bool> {
        match self {
            Self::Open => Some(false),
            Self::Resolved => Some(true),
            Self::Comment | Self::Unknown => None,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussionAnchor {
    pub base_sha: GitSha,
    pub start_sha: GitSha,
    pub head_sha: GitSha,
    pub position_type: DiscussionPosition,
    pub old_path: String,
    pub new_path: String,
    pub old_line: Option<SafeCount>,
    pub new_line: Option<SafeCount>,
    pub range: Option<PatchDiscussionRange>,
}

labelled!(
    DiscussionPosition {
        Text => "text",
        File => "file",
        Other => "other",
    }
);

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PatchDiscussionRange {
    pub start: PatchDiscussionLine,
    pub end: PatchDiscussionLine,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussionLine {
    pub old_line: Option<SafeCount>,
    pub new_line: Option<SafeCount>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchDiscussionNote {
    pub note_id: String,
    pub web_url: String,
    pub author: String,
    pub author_id: Option<UpstreamIdDto>,
    pub ours: bool,
    pub body: String,
    pub created_at: Option<Timestamp>,
    pub resolvable: Option<bool>,
    pub resolved: Option<bool>,
    pub resolved_by: Option<UpstreamIdDto>,
}
