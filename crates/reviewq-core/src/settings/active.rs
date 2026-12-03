//! The open Git hosting and issue tracker connections for the current settings revision, the
//! lease each one checks before it reaches its service, and the provider each connection names.

use std::sync::Arc;

use reviewq_protocol::api::settings::ConnectionKind;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{ProjectId, UserId};
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::Mutex;

use super::fields::declared;
use crate::actor::Actor;
use crate::changes::State as ChangeState;
use crate::changes::discussions::observations::DiscussionCache;
use crate::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use crate::providers::git_hosting::provider::{
    GitHostingConnection, GitHostingProvider, ReviewListing,
};
use crate::providers::ids::ProviderIds;
use crate::providers::issue_trackers::provider::{IssueTrackerConnection, IssueTrackerProvider};
use crate::settings::Settings;
use crate::settings::workspace::{CheckoutBinding, WorkspaceScope};
use crate::{Core, Error, WeakCore};

#[derive(Clone)]
pub struct ActiveConnections {
    pub revision: Revision,
    pub reader: Option<GitHostingConnection>,
    /// The memory the changes pages keep for `reader`'s change reads under this revision.
    pub changes: Option<Arc<ChangeState>>,
    pub tickets: Option<Arc<dyn IssueTrackerConnection>>,
    pub scope: Arc<WorkspaceScope>,
    pub collection_enabled: bool,
    pub configured: bool,
    /// The Git hosting connection's identity ID.
    pub identity_id: Option<UserId>,
}

/// The revision of the actual verified credentials used for remote I/O. It reaches core without
/// keeping it open, since core holds the connections that hold it.
#[derive(Clone)]
pub struct ConnectionLease {
    core: WeakCore,
    revision: Revision,
}

impl ConnectionLease {
    pub async fn check(&self) -> Result<(), Error> {
        if self.core.upgrade()?.settings().revision().await? != self.revision {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }
}

/// The connections opened from the saved settings, kept while the settings revision they were
/// opened under is current. Core holds one.
#[derive(Default)]
pub(crate) struct State {
    active: Mutex<Option<ActiveConnections>>,
}

impl Settings<'_> {
    /// The open connections, opened again when the durable settings revision changed.
    pub async fn connections(&self) -> Result<ActiveConnections, Error> {
        let current = self.revision().await?;
        let mut guard = self.core.0.settings.active.lock().await;
        if let Some(cached) = &*guard
            && cached.revision >= current
        {
            return Ok(cached.clone());
        }
        let saved = self.read_credentials(Actor::local_operator()).await?.value;
        let lease = ConnectionLease {
            core: self.core.downgrade(),
            revision: saved.revision,
        };
        let [hosting, tracker] = saved.by_kind;
        let configured = hosting.is_some() || tracker.is_some();
        let identity_id = hosting
            .as_ref()
            .and_then(|account| account.account.identity.id.parse().ok());
        let registries = self.core.providers()?;
        let tickets = match tracker {
            Some(saved) if saved.token.is_some() => Some(
                registries
                    .issue_trackers()
                    .get(&saved.account.connection.provider)
                    .map_err(|_| Error::Internal)?
                    .connect(&saved, lease.clone())?,
            ),
            _ => None,
        };
        let discussions = Arc::new(DiscussionCache::default());
        let (reader, collection_enabled) = match hosting {
            Some(saved) if saved.token.is_some() => (
                Some(
                    registries
                        .git_hosting()
                        .get(&saved.account.connection.provider)
                        .map_err(|_| Error::Internal)?
                        .connect(&saved, lease, discussions.clone())?,
                ),
                tickets.is_some(),
            ),
            Some(_) => (None, false),
            None => (None, false),
        };
        let changes = reader
            .as_ref()
            .map(|connection| {
                ChangeState::new(self.core, connection.changes.clone(), discussions).map(Arc::new)
            })
            .transpose()?;
        let active = ActiveConnections {
            revision: saved.revision,
            reader,
            changes,
            tickets,
            scope: Arc::new(saved.scope),
            collection_enabled,
            configured,
            identity_id,
        };
        *guard = Some(active.clone());
        Ok(active)
    }

    /// The current Git hosting reader, or `Unavailable` when none is connected.
    pub async fn reader(&self) -> Result<Arc<dyn ReviewListing>, Error> {
        self.connections()
            .await?
            .reader
            .map(|connection| connection.reviews)
            .ok_or(Error::Unavailable)
    }
}

/// The built Git hosting provider: the first the registry start-up installed lists.
pub(crate) fn git_hosting(core: &Core) -> Result<&Arc<dyn GitHostingProvider>, Error> {
    core.providers()?
        .git_hosting()
        .iter()
        .next()
        .ok_or(Error::Internal)
}

/// The built issue tracker provider: the first the registry start-up installed lists.
pub(crate) fn issue_tracker(core: &Core) -> Result<&Arc<dyn IssueTrackerProvider>, Error> {
    core.providers()?
        .issue_trackers()
        .iter()
        .next()
        .ok_or(Error::Internal)
}

/// The kind of connection `provider` makes; `InvalidRequest` when no registry holds it.
pub(super) fn kind_of(core: &Core, provider: &ProviderId) -> Result<ConnectionKind, Error> {
    Ok(declared(core.providers()?, provider)?.0)
}

/// The built Git hosting and issue tracker providers, as the readers of their own IDs.
pub fn provider_ids(core: &Core) -> Result<ProviderIds<'_>, Error> {
    Ok(ProviderIds::new(
        git_hosting(core)?.as_ref(),
        issue_tracker(core)?.as_ref(),
    ))
}

/// Checks a drafted checkout against the project with the Git hosting provider.
pub(super) async fn verify_draft_checkout(
    core: &Core,
    saved: &SavedConnection,
    project: ProjectId,
    checkout: AbsolutePath,
) -> Result<CheckoutBinding, Error> {
    core.providers()?
        .git_hosting()
        .get(&saved.account.connection.provider)?
        .verify_draft_checkout(saved, project, checkout)
        .await
}

/// The draft's syntactic form, from the provider it names, before a saved token is chosen.
pub(super) fn normalize(core: &Core, draft: Connection) -> Result<Connection, Error> {
    let registries = core.providers()?;
    match kind_of(core, &draft.provider)? {
        ConnectionKind::GitHosting => registries
            .git_hosting()
            .get(&draft.provider)?
            .normalize(draft),
        ConnectionKind::IssueTracker => registries
            .issue_trackers()
            .get(&draft.provider)?
            .normalize(draft),
    }
}

/// The account the provider the connection names answers for.
pub(super) async fn verify(
    core: &Core,
    authority: ConnectionAuthority,
) -> Result<VerifiedAccount, Error> {
    let registries = core.providers()?;
    let provider = &authority.connection.provider;
    match kind_of(core, provider)? {
        ConnectionKind::GitHosting => {
            registries
                .git_hosting()
                .get(provider)?
                .verify(authority)
                .await
        }
        ConnectionKind::IssueTracker => {
            registries
                .issue_trackers()
                .get(provider)?
                .verify(authority)
                .await
        }
    }
}

/// One catalog page from the provider the connection names. A search text over 200 characters
/// or with a control character is refused before any provider is asked.
pub(super) async fn catalog(
    core: &Core,
    authority: ConnectionAuthority,
    query: CatalogQuery,
) -> Result<CatalogPage, Error> {
    if query.text.as_ref().is_some_and(|text| {
        text.chars().take(201).count() > 200 || text.chars().any(char::is_control)
    }) {
        return Err(Error::InvalidRequest);
    }
    let registries = core.providers()?;
    let provider = &authority.connection.provider;
    match kind_of(core, provider)? {
        ConnectionKind::GitHosting => {
            registries
                .git_hosting()
                .get(provider)?
                .catalog(authority, query)
                .await
        }
        ConnectionKind::IssueTracker => {
            registries
                .issue_trackers()
                .get(provider)?
                .catalog(authority, query)
                .await
        }
    }
}
