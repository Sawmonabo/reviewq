//! The open Git hosting and issue tracker connections for the current settings revision, the
//! lease each one checks before it reaches its service, and the provider each connection names.

use std::sync::Arc;

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::Mutex;

use crate::access::{GITLAB, JIRA};
use crate::actor::Actor;
use crate::changes::State as ChangeState;
use crate::changes::discussions::observations::DiscussionCache;
use crate::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use crate::providers::git_hosting::provider::{
    GitHostingConnection, GitHostingProvider, ReviewListing,
};
use crate::providers::git_hosting::registry::GitHostingRegistry;
use crate::providers::issue_trackers::provider::{IssueTrackerConnection, IssueTrackerProvider};
use crate::providers::issue_trackers::registry::IssueTrackerRegistry;
use crate::settings::workspace::{CheckoutBinding, WorkspaceScope};
use crate::{Core, Error};

#[derive(Clone)]
pub struct ActiveSource {
    pub revision: Revision,
    pub reader: Option<GitHostingConnection>,
    /// The memory the changes pages keep for `reader`'s change reads under this revision.
    pub changes: Option<Arc<ChangeState>>,
    pub tickets: Option<Arc<dyn IssueTrackerConnection>>,
    pub scope: Arc<WorkspaceScope>,
    pub collection_enabled: bool,
    pub configured: bool,
    pub gitlab_account: Option<u64>,
}

/// The revision of the actual verified credentials used for remote I/O.
#[derive(Clone)]
pub struct ConnectionLease {
    core: Core,
    revision: Revision,
}

impl ConnectionLease {
    pub async fn check(&self) -> Result<(), Error> {
        if self.core.settings().revision().await? != self.revision {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }
}

/// The built Git hosting and issue tracker providers, and the connections opened from the saved
/// settings, kept while the settings revision they were opened under is current.
pub struct RuntimeSources {
    core: Core,
    git_hosting: GitHostingRegistry,
    issue_trackers: IssueTrackerRegistry,
    validation: Option<GitHostingConnection>,
    active: Mutex<Option<ActiveSource>>,
}

impl RuntimeSources {
    pub fn new(
        core: Core,
        git_hosting: GitHostingRegistry,
        issue_trackers: IssueTrackerRegistry,
        validation: Option<GitHostingConnection>,
    ) -> Self {
        Self {
            core,
            git_hosting,
            issue_trackers,
            validation,
            active: Mutex::new(None),
        }
    }

    /// Refreshes the immutable client snapshot when the durable settings revision changes.
    pub async fn current(&self) -> Result<ActiveSource, Error> {
        let current = self.core.settings().revision().await?;
        let mut guard = self.active.lock().await;
        if let Some(cached) = &*guard
            && cached.revision >= current
        {
            return Ok(cached.clone());
        }
        let saved = self
            .core
            .settings()
            .read_credentials(Actor::local_operator())
            .await?
            .value;
        let lease = ConnectionLease {
            core: self.core.clone(),
            revision: saved.revision,
        };
        let [git_hosting, issue_tracker] = saved.by_kind;
        let configured =
            git_hosting.is_some() || issue_tracker.is_some() || self.validation.is_some();
        let gitlab_account = git_hosting
            .as_ref()
            .and_then(|account| account.account.identity.id.parse().ok());
        let tickets = match issue_tracker {
            Some(saved) if saved.token.is_some() => {
                Some(self.issue_tracker()?.connect(&saved, lease.clone())?)
            }
            _ => None,
        };
        let discussions = Arc::new(DiscussionCache::default());
        let (reader, collection_enabled) = match git_hosting {
            Some(saved) if saved.token.is_some() => (
                Some(
                    self.git_hosting()?
                        .connect(&saved, lease, discussions.clone())?,
                ),
                tickets.is_some(),
            ),
            Some(_) => (None, false),
            None => (self.validation.clone(), self.validation.is_some()),
        };
        let changes = reader
            .as_ref()
            .map(|connection| {
                ChangeState::new(&self.core, connection.changes.clone(), discussions).map(Arc::new)
            })
            .transpose()?;
        let active = ActiveSource {
            revision: saved.revision,
            reader,
            changes,
            tickets,
            scope: Arc::new(saved.scope),
            collection_enabled,
            configured,
            gitlab_account,
        };
        *guard = Some(active.clone());
        Ok(active)
    }

    /// The current GitLab reader, or `Unavailable` when none is connected.
    pub async fn reader(&self) -> Result<Arc<dyn ReviewListing>, Error> {
        self.current()
            .await?
            .reader
            .map(|connection| connection.reviews)
            .ok_or(Error::Unavailable)
    }

    /// Checks a drafted checkout against the project with the Git hosting provider.
    pub async fn verify_draft_checkout(
        &self,
        saved: &SavedConnection,
        project: ProjectId,
        checkout: AbsolutePath,
    ) -> Result<CheckoutBinding, Error> {
        self.git_hosting()?
            .verify_draft_checkout(saved, project, checkout)
            .await
    }

    /// The draft's syntactic form, from the provider it names, before a saved token is chosen.
    pub(super) fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        match draft {
            Connection::GitLab { .. } => self.git_hosting()?.normalize(draft),
            Connection::Jira { .. } => self.issue_tracker()?.normalize(draft),
        }
    }

    /// The account the provider the connection names answers for.
    pub(super) async fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> Result<VerifiedAccount, Error> {
        match authority.connection {
            Connection::GitLab { .. } => self.git_hosting()?.verify(authority).await,
            Connection::Jira { .. } => self.issue_tracker()?.verify(authority).await,
        }
    }

    /// One catalog page from the provider the connection names. A search text over 200
    /// characters or with a control character is refused before any provider is asked.
    pub(super) async fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> Result<CatalogPage, Error> {
        if query.text.as_ref().is_some_and(|text| {
            text.chars().take(201).count() > 200 || text.chars().any(char::is_control)
        }) {
            return Err(Error::InvalidRequest);
        }
        match authority.connection {
            Connection::GitLab { .. } => self.git_hosting()?.catalog(authority, query).await,
            Connection::Jira { .. } => self.issue_tracker()?.catalog(authority, query).await,
        }
    }

    /// The built Git hosting provider.
    pub(super) fn git_hosting(&self) -> Result<&Arc<dyn GitHostingProvider>, Error> {
        let id = ProviderId::new(GITLAB.provider).map_err(|_| Error::Internal)?;
        self.git_hosting.get(&id)
    }

    /// The built issue tracker provider.
    pub(super) fn issue_tracker(&self) -> Result<&Arc<dyn IssueTrackerProvider>, Error> {
        let id = ProviderId::new(JIRA.provider).map_err(|_| Error::Internal)?;
        self.issue_trackers.get(&id)
    }
}
