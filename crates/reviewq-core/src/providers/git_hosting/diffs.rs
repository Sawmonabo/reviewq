//! A merge request's diffs as a Git hosting connection hands them over: the raw facts of its
//! revision, and a page of file diffs read as a stream.

use std::io::Read;

use reviewq_protocol::api::changes::PatchAvailability;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::MergeRequestId;

use crate::Result;
use crate::changes::{PatchPath, PatchRevision};
use crate::providers::http::Response;

/// The raw facts of a revision. Reading the provider's own reply into them is the provider's.
pub struct DiffRevision {
    pub refs: DiffRefs,
    /// How many files the merge request changes, as the provider counts them.
    pub changes_count: Option<u32>,
    /// The merge request row's own ID across the host, which the discussion observation keys
    /// on.
    pub upstream_id: Option<MergeRequestId>,
}

/// The three SHAs of the merge request's diff, and its own head.
pub struct DiffRefs {
    pub base: GitSha,
    pub start: GitSha,
    pub head: GitSha,
    pub source_head: GitSha,
}

/// One opened page of file diffs, and the page after it.
pub struct DiffPageResponse {
    pub response: Response,
    pub next: Option<u32>,
}

/// One file of a diff page, without its text.
pub struct DiffFileFacts {
    pub old_path: String,
    pub new_path: String,
    pub renamed: bool,
    pub created: bool,
    pub deleted: bool,
    /// What the provider says about the patch: binary, too large or collapsed.
    pub reported: Option<PatchAvailability>,
}

/// Where the next page of changed paths starts.
#[derive(Debug)]
pub struct PatchPathCursor {
    pub page: u32,
    pub after: String,
    pub partial: bool,
}

/// One page of a revision's changed paths.
#[derive(Debug)]
pub struct PatchPathPage {
    pub revision: PatchRevision,
    pub items: Vec<PatchPath>,
    pub next: Option<PatchPathCursor>,
    pub partial: bool,
}

/// A provider's decoder for one page of file diffs, in its own format.
pub trait DiffReader: Send {
    /// The next file, handing its patch text (UTF-8 bytes) to `body` exactly once; `None`
    /// after the last.
    fn next_file(
        &mut self,
        body: &mut dyn FnMut(&mut dyn Read) -> Result<()>,
    ) -> Result<Option<DiffFileFacts>>;

    /// The next file's old and new path only, its patch skipped; `None` after the last.
    fn next_paths(&mut self) -> Result<Option<(String, String)>>;

    /// Passes over the next file unread; false after the last.
    fn skip(&mut self) -> Result<bool>;

    /// Checks the page closes where the format says it does.
    fn finish(self: Box<Self>) -> Result<()>;
}
