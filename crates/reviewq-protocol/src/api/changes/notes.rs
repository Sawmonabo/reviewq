use serde::Serialize;

use super::{PatchDiscussion, PatchSearchCoverage};
use crate::api::changes::NoteKind;
use crate::ids::numbers::SafeCount;
use crate::ids::{PageCursor, PatchRevision, ReviewId};
use crate::reply::{Page, Success};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DiscussionSearch {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub coverage: PatchSearchCoverage,
    pub drafts_unavailable: bool,
    #[serde(flatten)]
    pub page: Page<DiscussionSearchMatch>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DiscussionSearchMatch {
    pub hit: PageCursor,
    pub kind: NoteKind,
    pub author: String,
    pub path: Option<String>,
    pub line: Option<SafeCount>,
    #[schemars(length(max = 400))]
    pub snippet: String,
    pub highlight_start: SafeCount,
    pub highlight_end: SafeCount,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct DiscussionDestination {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub thread: PatchDiscussion,
    pub note_id: String,
    pub kind: NoteKind,
    pub parent_discussion_id: Option<String>,
    pub matched: String,
    pub start_utf16: SafeCount,
    pub end_utf16: SafeCount,
    pub ordinal: SafeCount,
}

pub type DiscussionSearchResponse = Success<DiscussionSearch>;
pub type DiscussionDestinationResponse = Success<DiscussionDestination>;
