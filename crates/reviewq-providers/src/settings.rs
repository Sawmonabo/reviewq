//! Connection verification and catalog reads share the service's source network.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::access::{GITLAB, JIRA};
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::error::ProblemKind;
use reviewq_core::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use reviewq_core::providers::git_hosting::provider::{GitHostingConnection, GitHostingProvider};
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::{check_account, origin};
use reviewq_core::settings::ConnectionSources;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::provider::ProjectId;

use crate::jira::Jira;

mod scope;

pub struct SourceAccounts {
    network: Arc<HttpClient>,
    fixture: bool,
    git_hosting: GitHostingRegistry,
}

impl SourceAccounts {
    pub fn new(network: Arc<HttpClient>, fixture: bool, git_hosting: GitHostingRegistry) -> Self {
        Self {
            network,
            fixture,
            git_hosting,
        }
    }

    /// The built GitLab provider.
    fn gitlab(&self) -> Result<&Arc<dyn GitHostingProvider>, Error> {
        let id = ProviderId::new(GITLAB.provider).map_err(|_| Error::Internal)?;
        self.git_hosting.get(&id)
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
    ) -> Result<
        Arc<dyn reviewq_core::providers::issue_trackers::provider::IssueTrackerConnection>,
        Error,
    > {
        let token = saved.token.as_ref().ok_or(Error::Unauthorized)?;
        let cloud = saved.account.tenant.as_deref().ok_or(Error::Conflict)?;
        Ok(Arc::new(Jira::for_bound(
            self.network.clone(),
            &saved.account.connection,
            token,
            cloud,
            self.fixture,
            Some(lease),
        )?))
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        let Connection::Jira {
            site,
            email,
            token_type,
        } = draft
        else {
            return self.gitlab()?.normalize(draft);
        };
        let origin = origin(&site, self.fixture)
            .map_err(|_| Error::Provider(JIRA.problem(ProblemKind::InvalidAddress, None)))?
            .origin()
            .ascii_serialization();
        let (local, domain) = email.split_once('@').ok_or(Error::InvalidRequest)?;
        if local.is_empty()
            || domain.is_empty()
            || email.len() > 320
            || email.contains(':')
            || email
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Connection::Jira {
            site: origin,
            email,
            token_type,
        })
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move {
            if let Connection::GitLab { .. } = authority.connection {
                return self.gitlab()?.verify(authority).await;
            }
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            let cloud = pinned_account
                .as_ref()
                .and_then(|account| account.tenant.as_deref());
            let jira = Jira::connect(
                self.network.clone(),
                &connection,
                &token,
                cloud,
                self.fixture,
            )
            .await?;
            let identity = jira.identity().await?;
            check_account(pinned_account.as_ref(), &identity.id)?;
            let tenant = Some(jira.cloud_id().to_owned());
            Ok(VerifiedAccount {
                connection,
                identity,
                tenant,
            })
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
            if let Connection::GitLab { .. } = authority.connection {
                return self.gitlab()?.catalog(authority, query).await;
            }
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            let cloud = pinned_account
                .as_ref()
                .and_then(|account| account.tenant.as_deref());
            let jira = Jira::connect(
                self.network.clone(),
                &connection,
                &token,
                cloud,
                self.fixture,
            )
            .await?;
            if pinned_account.is_some() {
                check_account(pinned_account.as_ref(), &jira.identity().await?.id)?;
            }
            jira.catalog(query).await
        })
    }
}
