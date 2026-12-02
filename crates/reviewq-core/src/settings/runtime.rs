use std::sync::Arc;

use reviewq_protocol::ids::numbers::Revision;
use tokio::sync::Mutex;

use super::{ConnectionSources, SettingsStore};
use crate::actor::Actor;
use crate::changes::discussions::observations::DiscussionCache;
use crate::providers::git_hosting::provider::{GitHostingConnection, ReviewListing};
use crate::providers::issue_trackers::provider::IssueTrackerConnection;
use crate::settings::workspace::WorkspaceScope;
use crate::{Core, Error};

#[derive(Clone)]
pub struct ActiveSource {
    pub revision: Revision,
    pub reader: Option<GitHostingConnection>,
    pub tickets: Option<Arc<dyn IssueTrackerConnection>>,
    pub scope: Arc<WorkspaceScope>,
    pub collection_enabled: bool,
    pub configured: bool,
    pub gitlab_account: Option<u64>,
}

/// The revision of the actual verified credentials used for remote I/O.
#[derive(Clone)]
pub struct SourceLease {
    core: Core,
    revision: Revision,
}

impl SourceLease {
    pub async fn check(&self) -> Result<(), Error> {
        if self.core.settings().revision().await? != self.revision {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }
}

pub struct RuntimeSources {
    core: Core,
    sources: Arc<dyn ConnectionSources>,
    validation: Option<GitHostingConnection>,
    active: Mutex<Option<ActiveSource>>,
}

impl RuntimeSources {
    pub fn new(
        core: Core,
        sources: Arc<dyn ConnectionSources>,
        validation: Option<GitHostingConnection>,
    ) -> Self {
        Self {
            core,
            sources,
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
            .read_credentials(Actor::local_operator())
            .await?
            .value;
        let lease = SourceLease {
            core: self.core.clone(),
            revision: saved.revision,
        };
        let configured =
            saved.gitlab.is_some() || saved.jira.is_some() || self.validation.is_some();
        let gitlab_account = saved
            .gitlab
            .as_ref()
            .and_then(|account| account.account.identity.id.parse().ok());
        let tickets = match saved.jira {
            Some(jira) if jira.token.is_some() => {
                Some(self.sources.ticket_source(&jira, lease.clone())?)
            }
            _ => None,
        };
        let (reader, collection_enabled) = match saved.gitlab {
            Some(gitlab) if gitlab.token.is_some() => (
                Some(self.sources.review_source(
                    &gitlab,
                    lease,
                    Arc::new(DiscussionCache::default()),
                )?),
                tickets.is_some(),
            ),
            Some(_) => (None, false),
            None => (self.validation.clone(), self.validation.is_some()),
        };
        let active = ActiveSource {
            revision: saved.revision,
            reader,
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
}
