//! GitLab's half of one merge request's change reads: its revision, approvals, discussions,
//! draft notes, changed paths and diff pages, as raw facts core checks.

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::{
    DiffPageResponse, DiffReader, DiffRevision, PatchPathCursor, PatchPathPage,
};
use reviewq_core::providers::git_hosting::discussions::{
    ApprovalView, DiscussionDraft, DiscussionRows, DiscussionTarget, DraftRows, NoteAddress,
};
use reviewq_core::providers::git_hosting::provider::ChangeReads;
use reviewq_core::providers::http::ResponseReader;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{NoteId, UserId};

use super::client::GitLab;
use super::diffs::reader;

impl ChangeReads for GitLab {
    fn revision(&self, identity: MrIdentity) -> BoxFuture<'_, Result<DiffRevision, Error>> {
        Box::pin(async move { self.diff_revision(&identity).await })
    }

    fn approvals(
        &self,
        identity: MrIdentity,
        expected_head: Option<GitSha>,
        additional_reviewers: Vec<UserId>,
    ) -> BoxFuture<'_, Result<ApprovalView, Error>> {
        Box::pin(self.approval_view(identity, expected_head, additional_reviewers))
    }

    fn discussions(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        page: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<DiscussionRows, Error>> {
        Box::pin(async move {
            self.discussion_rows(&identity, &revision, page, limit)
                .await
        })
    }

    fn discussion_drafts(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
    ) -> BoxFuture<'_, Result<DraftRows, Error>> {
        Box::pin(async move { self.draft_rows(&identity, &revision).await })
    }

    fn discussion_draft(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        id: NoteId,
        account: UserId,
        author: String,
    ) -> BoxFuture<'_, Result<DiscussionDraft, Error>> {
        Box::pin(async move {
            self.draft_row(&identity, &revision, id, account, &author)
                .await
        })
    }

    fn discussion_drafts_fingerprint(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<[u8; 32], Error>> {
        Box::pin(async move { self.drafts_fingerprint(&identity).await })
    }

    fn discussion_target(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        address: NoteAddress,
    ) -> BoxFuture<'_, Result<DiscussionTarget, Error>> {
        Box::pin(async move { self.read_target(&identity, &revision, address).await })
    }

    fn diff_paths(
        &self,
        identity: MrIdentity,
        project_path: String,
        revision: String,
        cursor: Option<PatchPathCursor>,
    ) -> BoxFuture<'_, Result<PatchPathPage, Error>> {
        Box::pin(self.path_page(identity, project_path, revision, cursor))
    }

    fn diff_page(
        &self,
        identity: MrIdentity,
        page: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<DiffPageResponse, Error>> {
        Box::pin(async move { self.open_diff_page(&identity, page, limit).await })
    }

    fn diff_reader(&self, body: ResponseReader) -> Box<dyn DiffReader> {
        reader(body)
    }
}
