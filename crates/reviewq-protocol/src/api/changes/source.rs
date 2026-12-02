use serde::Serialize;

use crate::ids::numbers::SafeCount;
use crate::ids::{FileId, GitSha, PatchETag, PatchRevision, ReviewId};
use crate::reply::Success;

pub type PatchSourceResponse = Success<PatchSourcePage>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchSourcePage {
    pub review_id: ReviewId,
    pub revision: PatchRevision,
    pub file_id: FileId,
    pub base_sha: GitSha,
    pub start_sha: GitSha,
    pub head_sha: GitSha,
    #[serde(rename = "patchETag")]
    pub patch_etag: PatchETag,
    pub total_bytes: SafeCount,
    pub total_rows: SafeCount,
    #[schemars(length(max = 128))]
    pub rows: Vec<PatchSourceRow>,
    pub next: Option<PatchSourceCursor>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchSourceRow {
    pub row: SafeCount,
    pub hunk: Option<SafeCount>,
    pub old_line: Option<SafeCount>,
    pub new_line: Option<SafeCount>,
    /// The complete row's original half-open byte range.
    pub row_start: SafeCount,
    pub row_end: SafeCount,
    /// The returned fragment's original half-open byte range.
    pub source_start: SafeCount,
    pub source_end: SafeCount,
    #[schemars(length(max = 131072))]
    pub text: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PatchSourceCursor {
    pub row: SafeCount,
    pub byte: SafeCount,
}
