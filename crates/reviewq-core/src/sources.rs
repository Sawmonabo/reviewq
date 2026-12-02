use futures_util::future::BoxFuture;
use reviewq_protocol::api::changes::DiscussionResolution;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{GitSha, ReportHash, TicketKey};

use crate::Error;
use crate::access::GITLAB;
use crate::actor::Actor;
use crate::changes::ChangeSource;
use crate::error::ProblemKind;
use crate::events::Snapshot;
use crate::git_hosting::{GitLabOrigin, MrIdentity};
use crate::queue::{ReviewLookup, ReviewSource};
use crate::settings::ActiveSource;
use crate::settings::scope::BoardScope;
use crate::settings::workspace::CheckoutBinding;
use crate::workspace::{ConfiguredProject, WorkspaceStore};

mod project_history;
mod scope;
mod ticket_target;
mod tickets;
pub use project_history::{
    HistoryCandidate, HistoryPage, HistoryStart, OpenListing, ProjectHistoryPage,
    ProjectHistoryRow, ProjectHistoryStore, UpdateSeek,
};
pub(crate) use scope::issues as scoped_issues;
pub use scope::{MatchedReview, ScopedIssue, ScopedMatch, ScopedSprint, SourceObservation};
pub use tickets::{
    CommentOrder, TicketComment, TicketCommentPage, TicketDetail, TicketIdentity, TicketOpening,
    UnverifiedTrack,
};

/// Reads verified provider metadata outside the store transaction.
pub trait ReviewSourceReader: ChangeSource {
    fn verify_checkout(
        &self,
        project: ConfiguredProject,
        remote: String,
    ) -> BoxFuture<'_, Result<ConfiguredProject, Error>>;

    fn verify_launch_checkout(
        &self,
        project: ConfiguredProject,
        checkout: CheckoutBinding,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn review(&self, identity: MrIdentity) -> BoxFuture<'_, Result<ReviewSource, Error>>;
    fn trackable_review(
        &self,
        projects: Vec<ConfiguredProject>,
        canonical_url: String,
    ) -> BoxFuture<'_, Result<UnverifiedTrack, Error>>;
    fn authenticated_review_head(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<AuthenticatedReviewHead, Error>>;
    fn workflow_snapshot(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<WorkflowSnapshot, Error>>;
    fn discovery_evidence(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<DiscoveryEvidence, Error>>;

    fn reviews(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Vec<ReviewSource>, Error>>;
    /// The open merge requests of `project` that name one of `keys`, and GitLab's clock when it
    /// answered the first read of its lists. GitLab lists one it is merging apart from the
    /// others, so one that moves between the two lists while they are read is in neither; the
    /// open pass finds it among what changed since.
    fn ticket_reviews(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<OpenListing, Error>>;
    /// The page `seek` points at of the merge requests of `project` in every state, oldest
    /// update first, and where the read after it starts. A page too large to read is read
    /// again in smaller pages, so no merge request blocks the read.
    fn project_history_page(
        &self,
        project: ConfiguredProject,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ProjectHistoryPage, Error>>;
    /// The newest update of any merge request of `project`, or `None` while it has none.
    fn project_latest_update(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>>;
    /// Reads each candidate in its current state and keeps those whose title or source branch
    /// still names one of its keys, with the keys it names. A candidate GitLab no longer has
    /// is left out.
    fn verify_history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> BoxFuture<'_, Result<Vec<MatchedReview>, Error>>;

    /// Reads the merge request at `address` in one of the configured `projects`.
    fn resolve(
        &self,
        projects: Vec<ConfiguredProject>,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>>;

    /// Reads what a user-supplied target names from its text alone, with no provider call.
    /// `InvalidRequest` when malformed, `NotFound` for a URL at another origin.
    fn named(&self, target: &str) -> Result<ReviewTarget, Error>;

    /// How long GitLab's rate limit still asks ReviewQ to wait, or zero.
    fn rate_pause(&self) -> std::time::Duration;
}

/// What the text of a user-supplied target names.
pub enum ReviewTarget {
    MergeRequest(MergeRequestAddress),
    Ticket(TicketKey),
}

/// The merge request with this IID in the project at exactly this path on this origin.
#[derive(Clone)]
pub struct MergeRequestAddress {
    pub origin: GitLabOrigin,
    pub project_path: String,
    pub iid: MergeRequestIid,
}

pub enum ReviewResolution {
    Found(ReviewSource),
    Ambiguous(Vec<String>),
}

/// Finds the review `target` names. For a URL or project/IID: the stored review whose path
/// was current at the last successful refresh, when there is one, otherwise what `source`
/// reads in `projects`. For a ticket: its one open merge request, or its one closed or merged
/// one when none is open.
pub async fn resolve_review(
    store: &(impl ReviewLookup + ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    projects: Vec<ConfiguredProject>,
    target: String,
) -> Result<ReviewResolution, Error> {
    match source.named(&target)? {
        ReviewTarget::Ticket(key) => ticket_target::resolve(store, source, projects, key).await,
        ReviewTarget::MergeRequest(address) => {
            let review = match store.known_review(address.clone()).await? {
                Some(review) => review,
                None => source.resolve(projects, address).await?,
            };
            Ok(ReviewResolution::Found(review))
        }
    }
}

/// A board-filtered Jira issue with provider-verified fields.
#[derive(Debug)]
pub struct ScopedTicket {
    pub key: TicketKey,
    pub title: String,
    pub project: String,
    pub status_id: u64,
    pub status: String,
    pub assignee: Option<String>,
    pub priority: Option<String>,
    pub estimate: Option<f64>,
    pub estimate_warning: Option<String>,
}

pub struct TicketPage {
    pub items: Vec<ScopedTicket>,
    pub continuation: Option<String>,
}

pub trait TicketSourceReader: Send + Sync {
    fn archive_memberships(
        &self,
        board: BoardScope,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<Vec<(TicketKey, crate::queue::ArchiveMembership)>, Error>>;
    fn issue_identity(
        &self,
        key: TicketKey,
    ) -> BoxFuture<'_, Result<Option<TicketIdentity>, Error>>;
    fn issue_detail(
        &self,
        key: TicketKey,
        estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketOpening, Error>>;
    fn issue_comments(
        &self,
        key: TicketKey,
        expected_issue: u64,
        offset: u32,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketCommentPage, Error>>;
    fn invalidate_issue_details(&self, key: Option<&TicketKey>);
    fn sprints(
        &self,
        board: u64,
        offset: u32,
        include_closed: bool,
    ) -> BoxFuture<'_, Result<scope::SprintPage, Error>>;
    fn issues(
        &self,
        board: BoardScope,
        sprint: Option<u64>,
        continuation: Option<String>,
        limit: u16,
    ) -> BoxFuture<'_, Result<TicketPage, Error>>;

    /// How long Jira's rate limit still asks ReviewQ to wait, or zero.
    fn rate_pause(&self) -> std::time::Duration;
}

pub use scope::SprintPage;

/// Total compact records accepted in one atomic source publication.
pub const MAX_PUBLICATION_REVIEWS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshAttempt {
    pub id: EventCursor,
    pub settings_revision: Revision,
}

pub struct RefreshAdmission {
    pub receipt: Snapshot<RefreshReceipt>,
    pub started: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshState {
    Running,
    Succeeded,
    Failed,
    Superseded,
}

pub struct RefreshReceipt {
    pub attempt: RefreshAttempt,
    pub state: RefreshState,
    pub finished_at_ms: Option<i64>,
    pub total_rows: Option<u64>,
    pub error: Option<SourceFailure>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceSync {
    pub active: bool,
    pub last_attempt_at_ms: Option<i64>,
    pub last_success_at_ms: Option<i64>,
    pub error: Option<SourceFailure>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceFailure {
    Unavailable,
    TooLarge,
    Interrupted,
    /// The refresh read as many pages of a project's history as one refresh reads. What it read
    /// is saved, and the next refresh goes on from there.
    CatchingUp,
    /// GitLab or Jira answered for a reason the queue names in that provider's sentence. A
    /// stored wait keeps no length: the background refresh waits it out.
    Source {
        provider: &'static str,
        kind: ProblemKind,
    },
}

impl SourceFailure {
    /// What a failed refresh records for `error`. The refresh names the service of each
    /// refusal with [`Error::refused_by`], so a plain refusal is not a source's.
    pub fn of(error: &Error) -> Self {
        match error {
            Error::PayloadTooLarge => Self::TooLarge,
            Error::Provider(problem) => match problem.kind {
                ProblemKind::Unfinished => Self::CatchingUp,
                ProblemKind::WrongAddress
                | ProblemKind::GatewayPage
                | ProblemKind::BotCheck
                | ProblemKind::RefusedPage
                | ProblemKind::Refused
                | ProblemKind::RateLimited => Self::Source {
                    provider: problem.provider,
                    kind: problem.kind,
                },
                ProblemKind::InvalidAddress
                | ProblemKind::Rejected
                | ProblemKind::Unusable
                | ProblemKind::NotConnected
                | ProblemKind::TooSlow
                | ProblemKind::TicketUnverified
                | ProblemKind::CatchingUp => Self::Unavailable,
            },
            _ => Self::Unavailable,
        }
    }
}

pub trait SourceRefreshStore: Send + Sync + ProjectHistoryStore {
    fn refresh_sync(
        &self,
        actor: Actor,
        settings: Revision,
    ) -> BoxFuture<'_, Result<Snapshot<SourceSync>, Error>>;

    /// Starts a refresh under the current settings revision, or reports an active attempt.
    fn begin_refresh(
        &self,
        actor: Actor,
        revision: Revision,
    ) -> BoxFuture<'_, Result<RefreshAdmission, Error>>;

    fn refresh_receipt(
        &self,
        actor: Actor,
        id: EventCursor,
    ) -> BoxFuture<'_, Result<Snapshot<RefreshReceipt>, Error>>;

    /// Publishes a complete scan and its success together, or records a safe failure.
    fn finish_refresh(
        &self,
        attempt: RefreshAttempt,
        result: Result<SourceObservation, SourceFailure>,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn retained_reviews(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<MrIdentity>, Error>>;
    fn loaded_sprint_catalog(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<ScopedSprint>, Error>>;

    /// Marks an unfinished attempt after the previous service process has exited.
    fn recover_refresh(&self, actor: Actor) -> BoxFuture<'_, Result<(), Error>>;
}

/// Refreshes the compact queue from the currently configured projects.
pub async fn refresh_queue(
    store: &(impl WorkspaceStore + SourceRefreshStore + ?Sized),
    context: ActiveSource,
    actor: Actor,
    attempt: RefreshAttempt,
) -> Result<(), Error> {
    let result = async {
        let workspace = store.workspace_context(actor).await?.value;
        if workspace.revision != context.revision || context.revision != attempt.settings_revision {
            return Err(Error::StaleRevision);
        }
        let reader = context.reader.as_deref().ok_or(Error::Unavailable)?;
        match context.tickets {
            Some(jira) => {
                scope::collect(
                    store,
                    reader,
                    jira.as_ref(),
                    &context.scope,
                    workspace.projects,
                    attempt,
                )
                .await
            }
            None => scan(reader, workspace.projects)
                .await
                .map(SourceObservation::validation),
        }
    }
    .await;
    let observation = result.map_err(|error| SourceFailure::of(&error));
    if let Err(error) = store.finish_refresh(attempt, observation).await {
        let _ = store
            .finish_refresh(attempt, Err(SourceFailure::Unavailable))
            .await;
        return Err(error);
    }
    Ok(())
}

async fn scan(
    source: &dyn ReviewSourceReader,
    projects: Vec<ConfiguredProject>,
) -> Result<Vec<ReviewSource>, Error> {
    let mut reviews = Vec::new();
    for project in projects {
        let records = source
            .reviews(project)
            .await
            .map_err(|error| error.refused_by(&GITLAB))?;
        if records.len() > MAX_PUBLICATION_REVIEWS - reviews.len() {
            return Err(Error::PayloadTooLarge);
        }
        reviews.extend(records);
    }
    Ok(reviews)
}

/// The current MR state and actor observed through the same authorized source.
pub struct AuthenticatedReviewHead {
    pub identity: MrIdentity,
    pub head_sha: GitSha,
    pub state: MergeRequestState,
    pub authenticated_actor: u64,
}

/// One full authorized GitLab observation pinned to a particular MR head.
pub struct WorkflowSnapshot {
    pub review: ReviewSource,
    pub authenticated_actor: u64,
    pub personal_approval: Option<bool>,
    pub approved_reviewers: Option<Vec<u64>>,
    pub observed_at_ms: i64,
    pub discussions: Vec<WorkflowDiscussion>,
    pub discussion_fingerprint: [u8; 32],
}

pub struct DiscoveryEvidence {
    pub review: ReviewSource,
    pub authenticated_actor: u64,
    pub approved_reviewers: Option<Vec<u64>>,
    pub discussions: Option<Vec<DiscoveryDiscussion>>,
    pub discussion_fingerprint: Option<[u8; 32]>,
    pub observed_at_ms: i64,
}

pub struct DiscoveryDiscussion {
    pub resolution: DiscussionResolution,
    pub notes: Vec<DiscussionNoteTime>,
}

pub struct DiscussionNoteTime {
    pub author: u64,
    pub created_at_ms: i64,
}

impl From<&WorkflowNote> for DiscussionNoteTime {
    fn from(note: &WorkflowNote) -> Self {
        Self {
            author: note.author,
            created_at_ms: note.created_at_ms,
        }
    }
}

impl WorkflowSnapshot {
    pub fn reviewer_approval(&self, reviewers: &std::collections::BTreeSet<u64>) -> Option<bool> {
        self.approved_reviewers
            .as_ref()
            .map(|approved| approved.iter().any(|actor| reviewers.contains(actor)))
    }
}

pub struct WorkflowDiscussion {
    pub id: String,
    pub root_note_id: Option<u64>,
    pub resolved_by: Option<u64>,
    pub resolution: DiscussionResolution,
    pub notes: Vec<WorkflowNote>,
}

pub struct WorkflowNote {
    pub id: u64,
    pub author: u64,
    pub body_hash: ReportHash,
    pub positioned_head: Option<reviewq_protocol::ids::GitSha>,
    pub created_at_ms: i64,
}
