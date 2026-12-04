//! The Git hosting contract: the provider, built once per kind, and the connection it opens for
//! each saved connection, with what their reads return.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::changes::DiscussionResolution;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::provider::{MergeRequestIid, NoteId, ProjectId, UserId};
use reviewq_protocol::ids::{GitSha, ReportHash, TicketKey};
use reviewq_utils::fs::AbsolutePath;
use url::Url;

use super::descriptor::GitHostingDescriptor;
use super::diffs::{DiffPageResponse, DiffReader, DiffRevision, PatchPathCursor, PatchPathPage};
use super::discussions::{
    ApprovalView, DiscussionDraft, DiscussionRows, DiscussionTarget, DraftRows, NoteAddress,
};
use super::links::LinkTarget;
use super::reviews::{ConfiguredProject, ReviewSource};
use super::update_seek::UpdateSeek;
use super::{GitHostingOrigin, MrIdentity};
use crate::Result;
use crate::changes::discussions::observations::DiscussionCache;
use crate::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use crate::providers::http::ResponseReader;
use crate::queue::MatchedReview;
use crate::settings::ConnectionLease;
use crate::settings::workspace::{
    CheckoutBinding, RepositoryBinding, RepositoryDraft, WorkspaceDraft,
};

/// A Git hosting provider, built once at start-up from its services. It holds no connection.
pub trait GitHostingProvider: Send + Sync {
    fn descriptor(&self) -> &'static GitHostingDescriptor;

    /// Cleans up entered values before a token is chosen.
    fn normalize(&self, draft: Connection) -> Result<Connection>;

    /// Tests a connection.
    fn verify(&self, authority: ConnectionAuthority) -> BoxFuture<'_, Result<VerifiedAccount>>;

    /// Projects, reviewers and reviewer suggestions.
    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage>>;

    /// Whether a local checkout belongs to `project`.
    fn verify_draft_checkout<'a>(
        &'a self,
        connection: &'a SavedConnection,
        project: ProjectId,
        checkout: AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding>>;

    /// The Git hosting half of checking a workspace: each repository in draft order, with
    /// `skill_rule` called for a repository without a checkout right after its project is read.
    fn verify_projects<'a>(
        &'a self,
        connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        skill_rule: &'a (dyn Fn(&RepositoryDraft) -> Result<()> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedProjects>>;

    /// Opens a connection. It keeps `discussions` for its two workflow reads, which drop a
    /// changed observation inside their discussion read.
    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
        discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection>;

    /// The text this provider writes for `text` as an ID of `kind`, or `None` when it is not
    /// one. No network.
    fn canonical_id(&self, kind: GitHostingIdKind, text: &str) -> Option<String>;

    /// A web link to a project, merge request, note, commit or file under `origin`, parsed once
    /// by [`crate::providers::link_base`].
    fn link(&self, origin: &Url, target: LinkTarget<'_>) -> Url;
}

/// One saved connection, open: finding and listing merge requests, and one merge request's
/// change reads.
#[derive(Clone)]
pub struct GitHostingConnection {
    pub reviews: Arc<dyn ReviewListing>,
    pub changes: Arc<dyn ChangeReads>,
}

/// Finds, lists and checks the merge requests of one saved connection, outside the store
/// transaction.
pub trait ReviewListing: Send + Sync {
    fn verify_launch_checkout(
        &self,
        project: ConfiguredProject,
        checkout: CheckoutBinding,
    ) -> BoxFuture<'_, Result<()>>;

    /// The merge request `identity` names as it is now; `None` when it is in a state ReviewQ
    /// does not know, where a reader keeps what it stored of it.
    fn review(&self, identity: MrIdentity) -> BoxFuture<'_, Result<Option<ReviewSource>>>;
    fn trackable_review(
        &self,
        projects: Vec<ConfiguredProject>,
        canonical_url: String,
    ) -> BoxFuture<'_, Result<UnverifiedTrack>>;
    fn authenticated_review_head(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<AuthenticatedReviewHead>>;
    fn workflow_snapshot(&self, identity: MrIdentity) -> BoxFuture<'_, Result<WorkflowSnapshot>>;
    fn discovery_evidence(&self, identity: MrIdentity) -> BoxFuture<'_, Result<DiscoveryEvidence>>;

    /// The path the Git host shows `project` at now.
    fn project_path(&self, project: ConfiguredProject) -> BoxFuture<'_, Result<String>>;
    /// The page `seek` points at of `project`'s merge requests in `list`, oldest update first,
    /// each with the tickets it names, and where the read after it starts. `path` is the
    /// project's path, as [`Self::project_path`] read it. A page too large to read is read
    /// again in smaller pages, so no merge request blocks the read.
    fn review_page(
        &self,
        project: ConfiguredProject,
        path: String,
        list: ReviewList,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ReviewPage>>;
    /// The page `seek` points at of the merge requests of `project` in every state, oldest
    /// update first, and where the read after it starts. A page too large to read is read
    /// again in smaller pages, so no merge request blocks the read.
    fn project_history_page(
        &self,
        project: ConfiguredProject,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ProjectHistoryPage>>;
    /// The newest update of any merge request of `project`, or `None` while it has none.
    fn project_latest_update(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Option<i64>>>;
    /// Reads each candidate in its current state and keeps those whose title or source branch
    /// still names one of its keys, with the keys it names. A candidate the Git host no longer
    /// has is left out; one in a state ReviewQ does not know is kept with no review read.
    fn verify_history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> BoxFuture<'_, Result<Vec<MatchedReview>>>;

    /// Reads the merge request at `address` in one of the configured `projects`.
    fn resolve(
        &self,
        projects: Vec<ConfiguredProject>,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<ReviewSource>>;

    /// Reads what a user-supplied target names from its text alone, with no provider call.
    /// `InvalidRequest` when malformed, `NotFound` for a URL at another origin.
    fn named(&self, target: &str) -> Result<ReviewTarget>;

    /// How long the Git host's rate limit still asks ReviewQ to wait, or zero.
    fn rate_pause(&self) -> Duration;
}

/// What the text of a user-supplied target names.
pub enum ReviewTarget {
    MergeRequest(MergeRequestAddress),
    Ticket(TicketKey),
}

/// The merge request with this IID in the project at exactly this path on this origin.
#[derive(Clone)]
pub struct MergeRequestAddress {
    pub origin: GitHostingOrigin,
    pub project_path: String,
    pub iid: MergeRequestIid,
}

/// One merge request's revision, diffs, discussions and approvals, as raw facts core checks.
pub trait ChangeReads: Send + Sync {
    /// What the merge request row says about its revision. Core builds and checks the revision
    /// from it.
    fn revision(&self, identity: MrIdentity) -> BoxFuture<'_, Result<DiffRevision>>;

    fn approvals(
        &self,
        identity: MrIdentity,
        expected_head: Option<GitSha>,
        additional_reviewers: Vec<UserId>,
    ) -> BoxFuture<'_, Result<ApprovalView>>;

    fn discussions(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        page: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<DiscussionRows>>;

    fn discussion_drafts(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
    ) -> BoxFuture<'_, Result<DraftRows>>;

    /// Reads one draft note again and builds it as `discussion_drafts` would, for core to
    /// compare with its witness.
    fn discussion_draft(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        id: NoteId,
        account: UserId,
        author: String,
    ) -> BoxFuture<'_, Result<DiscussionDraft>>;

    /// The fingerprint `discussion_drafts` gives the merge request's draft notes, read without
    /// the account, for core to check an empty list it kept.
    fn discussion_drafts_fingerprint(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<[u8; 32]>>;

    fn discussion_target(
        &self,
        identity: MrIdentity,
        revision: DiffRevision,
        address: NoteAddress,
    ) -> BoxFuture<'_, Result<DiscussionTarget>>;

    fn diff_paths(
        &self,
        identity: MrIdentity,
        project_path: String,
        revision: String,
        cursor: Option<PatchPathCursor>,
    ) -> BoxFuture<'_, Result<PatchPathPage>>;

    /// Opens one page of the merge request's file diffs. Core reads the response to the end,
    /// at most once.
    fn diff_page(
        &self,
        identity: MrIdentity,
        page: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<DiffPageResponse>>;

    /// The provider's decoder for one opened page, in its own format. Runs on a blocking
    /// thread.
    fn diff_reader(&self, body: ResponseReader) -> Box<dyn DiffReader>;
}

/// The kinds of ID a Git hosting provider owns and checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GitHostingIdKind {
    Project,
    MergeRequest,
    MergeRequestRow,
    User,
    Note,
    ApprovalRule,
}

/// The repositories of a workspace draft, each checked on the Git host.
pub struct VerifiedProjects {
    pub repositories: Vec<RepositoryBinding>,
}

pub struct UnverifiedTrack {
    pub review: ReviewSource,
    pub candidate_tickets: Vec<TicketKey>,
}

pub struct ProjectHistoryRow {
    pub iid: MergeRequestIid,
    pub title: String,
    pub branch: String,
    pub updated_at_ms: i64,
    pub closed: bool,
    /// The tickets the title or source branch names, for an open merge request too.
    pub keys: Vec<TicketKey>,
}

pub struct ProjectHistoryPage {
    pub rows: Vec<ProjectHistoryRow>,
    pub more: bool,
    /// Where the read after this one starts.
    pub next: UpdateSeek,
}

/// A merge request list of one project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewList {
    /// The open merge requests.
    Open,
    /// The ones the Git host is merging, which it lists apart from the open ones.
    Merging,
    /// Every merge request, in any state.
    All,
}

/// One page of a merge request list, oldest update first.
pub struct ReviewPage {
    pub rows: Vec<ListedReview>,
    pub more: bool,
    /// Where the read after this one starts.
    pub next: UpdateSeek,
    /// The Git host's clock when it answered, when it sent a valid one.
    pub answered_at_ms: Option<i64>,
}

/// A merge request as a list holds it.
pub struct ListedReview {
    pub iid: MergeRequestIid,
    /// Every ticket the title or source branch names.
    pub keys: Vec<TicketKey>,
    pub listed: Listed,
}

/// What a list says of one merge request.
pub enum Listed {
    Review(ReviewSource),
    /// A merge request in `MergeRequestState` listed with no head commit: a reader that keeps
    /// it reads it on its own.
    HeadMissing(MergeRequestState),
    /// A merge request in a state ReviewQ does not know, which keeps what was stored.
    UnknownState,
}

#[derive(Clone)]
pub struct HistoryCandidate {
    pub iid: MergeRequestIid,
    pub keys: Vec<TicketKey>,
    /// Its update as last read, which orders a lookup's reads newest first.
    pub updated_at_ms: i64,
}

/// The current MR state and actor observed through the same authorized source.
pub struct AuthenticatedReviewHead {
    pub identity: MrIdentity,
    pub head_sha: GitSha,
    pub state: MergeRequestState,
    pub authenticated_actor: UserId,
}

/// One full authorized observation of a merge request, pinned to its head.
pub struct WorkflowSnapshot {
    pub review: ReviewSource,
    pub authenticated_actor: UserId,
    pub personal_approval: Option<bool>,
    pub approved_reviewers: Option<Vec<UserId>>,
    pub observed_at_ms: i64,
    pub discussions: Vec<WorkflowDiscussion>,
    pub discussion_fingerprint: [u8; 32],
}

impl WorkflowSnapshot {
    pub fn reviewer_approval(&self, reviewers: &BTreeSet<UserId>) -> Option<bool> {
        self.approved_reviewers
            .as_ref()
            .map(|approved| approved.iter().any(|actor| reviewers.contains(actor)))
    }
}

pub struct DiscoveryEvidence {
    pub review: ReviewSource,
    pub authenticated_actor: UserId,
    pub approved_reviewers: Option<Vec<UserId>>,
    pub discussions: Option<Vec<DiscoveryDiscussion>>,
    pub discussion_fingerprint: Option<[u8; 32]>,
    pub observed_at_ms: i64,
}

pub struct DiscoveryDiscussion {
    pub resolution: DiscussionResolution,
    pub notes: Vec<DiscussionNoteTime>,
}

pub struct DiscussionNoteTime {
    pub author: UserId,
    pub created_at_ms: i64,
}

impl From<&WorkflowNote> for DiscussionNoteTime {
    fn from(note: &WorkflowNote) -> Self {
        Self {
            author: note.author.clone(),
            created_at_ms: note.created_at_ms,
        }
    }
}

pub struct WorkflowDiscussion {
    pub id: String,
    pub root_note_id: Option<NoteId>,
    pub resolved_by: Option<UserId>,
    pub resolution: DiscussionResolution,
    pub notes: Vec<WorkflowNote>,
}

pub struct WorkflowNote {
    pub id: NoteId,
    pub author: UserId,
    pub body_hash: ReportHash,
    pub positioned_head: Option<GitSha>,
    pub created_at_ms: i64,
}
