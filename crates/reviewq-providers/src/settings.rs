//! Connection verification and catalog reads, sent to the provider each connection names.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::access::{GITLAB, JIRA};
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use reviewq_core::providers::git_hosting::provider::{GitHostingConnection, GitHostingProvider};
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::issue_trackers::provider::{
    IssueTrackerConnection, IssueTrackerProvider,
};
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::settings::ConnectionSources;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::provider::ProjectId;

mod scope;

pub struct SourceAccounts {
    git_hosting: GitHostingRegistry,
    issue_trackers: IssueTrackerRegistry,
}

impl SourceAccounts {
    pub fn new(git_hosting: GitHostingRegistry, issue_trackers: IssueTrackerRegistry) -> Self {
        Self {
            git_hosting,
            issue_trackers,
        }
    }

    /// The built GitLab provider.
    fn gitlab(&self) -> Result<&Arc<dyn GitHostingProvider>, Error> {
        let id = ProviderId::new(GITLAB.provider).map_err(|_| Error::Internal)?;
        self.git_hosting.get(&id)
    }

    /// The built Jira provider.
    fn jira(&self) -> Result<&Arc<dyn IssueTrackerProvider>, Error> {
        let id = ProviderId::new(JIRA.provider).map_err(|_| Error::Internal)?;
        self.issue_trackers.get(&id)
    }
}

impl ConnectionSources for SourceAccounts {
    fn verify_draft_checkout<'a>(
        &'a self,
        gitlab: &'a SavedConnection,
        project: ProjectId,
        checkout: reviewq_utils::fs::AbsolutePath,
    ) -> BoxFuture<'a, Result<reviewq_core::settings::workspace::CheckoutBinding, Error>> {
        Box::pin(async move {
            self.gitlab()?
                .verify_draft_checkout(gitlab, project, checkout)
                .await
        })
    }
    fn verify_scope<'a>(
        &'a self,
        gitlab: &'a SavedConnection,
        jira: &'a SavedConnection,
        draft: reviewq_core::settings::workspace::WorkspaceDraft,
    ) -> BoxFuture<'a, Result<reviewq_core::settings::workspace::WorkspaceScope, Error>> {
        Box::pin(self.validate_workspace(gitlab, jira, draft))
    }
    fn review_source(
        &self,
        saved: &SavedConnection,
        lease: reviewq_core::settings::SourceLease,
        discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection, Error> {
        self.gitlab()?.connect(saved, lease, discussions)
    }

    fn ticket_source(
        &self,
        saved: &SavedConnection,
        lease: reviewq_core::settings::SourceLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>, Error> {
        self.jira()?.connect(saved, lease)
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        match draft {
            Connection::GitLab { .. } => self.gitlab()?.normalize(draft),
            Connection::Jira { .. } => self.jira()?.normalize(draft),
        }
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move {
            match authority.connection {
                Connection::GitLab { .. } => self.gitlab()?.verify(authority).await,
                Connection::Jira { .. } => self.jira()?.verify(authority).await,
            }
        })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        Box::pin(async move {
            if query.text.as_ref().is_some_and(|text| {
                text.chars().take(201).count() > 200 || text.chars().any(char::is_control)
            }) {
                return Err(Error::InvalidRequest);
            }
            match authority.connection {
                Connection::GitLab { .. } => self.gitlab()?.catalog(authority, query).await,
                Connection::Jira { .. } => self.jira()?.catalog(authority, query).await,
            }
        })
    }
}
