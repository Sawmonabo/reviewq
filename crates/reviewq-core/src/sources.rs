use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};

use crate::Error;
use crate::access::GITLAB;
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::events::Snapshot;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{ReviewListing, ReviewTarget};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::issue_trackers::provider::ScopedSprint;
use crate::queue::ReviewLookup;
use crate::settings::ActiveSource;
use crate::workspace::WorkspaceStore;

mod project_history;
mod scope;
mod ticket_target;
pub use project_history::{HistoryPage, HistoryStart, ProjectHistoryStore};
pub(crate) use scope::issues as scoped_issues;
pub use scope::{MatchedReview, ScopedIssue, ScopedMatch, SourceObservation};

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
    source: &dyn ReviewListing,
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
        let reader = context
            .reader
            .as_ref()
            .map(|connection| connection.reviews.as_ref())
            .ok_or(Error::Unavailable)?;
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
    source: &dyn ReviewListing,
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
