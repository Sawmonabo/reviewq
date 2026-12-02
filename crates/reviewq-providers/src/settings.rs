//! Connection verification and catalog reads share the service's source network.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::access::{GITLAB, JIRA};
use reviewq_core::error::ProblemKind;
use reviewq_core::settings::scope::{Connection, VerifiedAccount};
use reviewq_core::settings::{
    CatalogKind, CatalogPage, CatalogQuery, ConnectionAuthority, ConnectionSources, ProjectView,
    SecretToken,
};
use url::{Host, Url};

mod scope;

use reviewq_protocol::ids::provider::ProjectId;

use crate::jira::Jira;
use crate::{GitLab, SourceNetwork};

pub struct SourceAccounts {
    network: Arc<SourceNetwork>,
    scratch: PathBuf,
    fixture: bool,
}

impl SourceAccounts {
    pub fn new(network: Arc<SourceNetwork>, scratch: PathBuf, fixture: bool) -> Self {
        Self {
            network,
            scratch,
            fixture,
        }
    }

    pub fn gitlab(&self, origin: &str, token: &SecretToken) -> Result<GitLab, Error> {
        GitLab::authenticated(
            origin,
            Some(token.expose()),
            self.scratch.clone(),
            self.network.clone(),
            self.fixture,
        )
    }
}

impl ConnectionSources for SourceAccounts {
    fn verify_draft_checkout<'a>(
        &'a self,
        gitlab: &'a reviewq_core::settings::SavedConnection,
        project: ProjectId,
        checkout: reviewq_utils::fs::AbsolutePath,
    ) -> BoxFuture<'a, Result<reviewq_core::settings::scope::CheckoutBinding, Error>> {
        Box::pin(async move {
            let Connection::GitLab { origin } = &gitlab.account.connection else {
                return Err(Error::InvalidRequest);
            };
            let source = self.gitlab(origin, gitlab.token.as_ref().ok_or(Error::Unauthorized)?)?;
            scope::checked_checkout(&source, project, &checkout).await
        })
    }
    fn verify_scope<'a>(
        &'a self,
        gitlab: &'a reviewq_core::settings::SavedConnection,
        jira: &'a reviewq_core::settings::SavedConnection,
        draft: reviewq_core::settings::scope::WorkspaceDraft,
    ) -> BoxFuture<'a, Result<reviewq_core::settings::scope::WorkspaceScope, Error>> {
        Box::pin(self.validate_workspace(gitlab, jira, draft))
    }
    fn review_source(
        &self,
        saved: &reviewq_core::settings::SavedConnection,
        lease: reviewq_core::settings::SourceLease,
    ) -> Result<Arc<dyn reviewq_core::sources::ReviewSourceReader>, Error> {
        let Connection::GitLab { origin } = &saved.account.connection else {
            return Err(Error::InvalidRequest);
        };
        let token = saved.token.as_ref().ok_or(Error::Unauthorized)?;
        let account = saved
            .account
            .identity
            .id
            .parse::<u64>()
            .ok()
            .filter(|id| (1..=i64::MAX as u64).contains(id))
            .ok_or(Error::Conflict)?;
        Ok(Arc::new(
            self.gitlab(origin, token)?
                .with_account(account)
                .with_lease(lease),
        ))
    }

    fn ticket_source(
        &self,
        saved: &reviewq_core::settings::SavedConnection,
        lease: reviewq_core::settings::SourceLease,
    ) -> Result<Arc<dyn reviewq_core::sources::TicketSourceReader>, Error> {
        let token = saved.token.as_ref().ok_or(Error::Unauthorized)?;
        let cloud = saved.account.cloud_id.as_deref().ok_or(Error::Conflict)?;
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
        let texts = match draft {
            Connection::GitLab { .. } => &GITLAB,
            Connection::Jira { .. } => &JIRA,
        };
        let origin = origin(draft.origin(), self.fixture)
            .map_err(|_| Error::Provider(texts.problem(ProblemKind::InvalidAddress, None)))?
            .origin()
            .ascii_serialization();
        Ok(match draft {
            Connection::GitLab { .. } => Connection::GitLab { origin },
            Connection::Jira {
                email, token_type, ..
            } => {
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
                Connection::Jira {
                    site: origin,
                    email,
                    token_type,
                }
            }
        })
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move {
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            let (identity, cloud_id) = match &connection {
                Connection::GitLab { origin } => {
                    let gitlab = self.gitlab(origin, &token)?;
                    let identity = gitlab.current_user().await?;
                    check_account(pinned_account.as_ref(), &identity.id)?;
                    gitlab
                        .project_catalog(CatalogQuery {
                            kind: CatalogKind::Projects(ProjectView::Member),
                            text: None,
                            states: Vec::new(),
                            saved_reviewer_ids: Vec::new(),
                            offset: 0,
                        })
                        .await?;
                    (identity, None)
                }
                Connection::Jira { .. } => {
                    let cloud = pinned_account
                        .as_ref()
                        .and_then(|account| account.cloud_id.as_deref());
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
                    (identity, Some(jira.cloud_id().to_owned()))
                }
            };
            Ok(VerifiedAccount {
                connection,
                identity,
                cloud_id,
            })
        })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        Box::pin(async move {
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            if query.text.as_ref().is_some_and(|text| {
                text.chars().take(201).count() > 200 || text.chars().any(char::is_control)
            }) {
                return Err(Error::InvalidRequest);
            }
            match &connection {
                Connection::GitLab { origin } => {
                    let gitlab = self.gitlab(origin, &token)?;
                    let reviewers = query.kind == CatalogKind::Reviewers;
                    if reviewers || pinned_account.is_some() {
                        check_account(pinned_account.as_ref(), &gitlab.current_user().await?.id)?;
                    }
                    if reviewers {
                        gitlab.reviewer_catalog(query).await
                    } else {
                        gitlab.project_catalog(query).await
                    }
                }
                Connection::Jira { .. } => {
                    let cloud = pinned_account
                        .as_ref()
                        .and_then(|account| account.cloud_id.as_deref());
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
                }
            }
        })
    }
}

fn check_account(account: Option<&VerifiedAccount>, observed: &str) -> Result<(), Error> {
    if account.is_some_and(|account| account.identity.id != observed) {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) fn origin(value: &str, fixture: bool) -> Result<Url, Error> {
    if value.len() > 512 || value.chars().any(char::is_control) {
        return Err(Error::InvalidRequest);
    }
    let url = Url::parse(value).map_err(|_| Error::InvalidRequest)?;
    let loopback = matches!(url.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(Host::Ipv6(ip)) if ip.is_loopback());
    let scheme = if fixture {
        loopback && matches!(url.scheme(), "http" | "https")
    } else {
        url.scheme() == "https"
    };
    if !scheme
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidRequest);
    }
    Ok(url)
}

pub(crate) fn safe_label(value: &str, max: usize) -> Result<String, Error> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(Error::Unavailable);
    }
    Ok(value.to_owned())
}
