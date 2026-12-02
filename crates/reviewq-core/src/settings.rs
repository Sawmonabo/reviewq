//! Bounded credential selection and provider validation for workspace settings, and the
//! settings view: testing, saving and disconnecting connections under the settings revision.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_store::{Schema, WriteTransaction};
use rusqlite::{Connection as Database, params};

use crate::actor::Actor;
use crate::changes::discussions::observations::DiscussionCache;
use crate::events::{self, Snapshot, snapshot};
use crate::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, DraftConnection, Identity,
    SavedConnection, SecretToken, VerifiedAccount,
};
use crate::providers::git_hosting::provider::GitHostingConnection;
use crate::providers::git_hosting::reviews::ReviewAuthor;
use crate::providers::issue_trackers::provider::IssueTrackerConnection;
use crate::settings::scope::Provider;
use crate::settings::workspace::{CheckoutBinding, WorkspaceDraft, WorkspaceScope};
use crate::sqlite::queue::tracking::retain_current_tickets;
use crate::sqlite::settings::scope::{discovery_changed, replace};
use crate::sqlite::settings::{account, kind, pinned, save, view};
use crate::sqlite::workspace::advance_queue;
use crate::{Core, Error};

pub use checkout::read_checkout;
pub use reduction::{ReducedWorkspace, local_reduction};
pub use runtime::{ActiveSource, RuntimeSources, SourceLease};
pub use skills::{NativeSkill, NativeSkillOption, NativeSkillReader, NativeSkills};

mod checkout;
mod reduction;
mod runtime;
pub mod scope;
mod skills;
pub mod workspace;

/// The settings tables: connections and their tokens, the workspace, and the settings revision.
pub(crate) const SCHEMA: Schema = Schema::new("settings", &[include_str!("settings/tables.sql")]);

pub enum TokenChange {
    Keep,
    Replace(SecretToken),
}

pub trait ConnectionSources: Send + Sync {
    /// Performs syntactic normalization before the application selects a stored token.
    fn normalize(&self, draft: Connection) -> Result<Connection, Error>;

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>>;

    fn verify_draft_checkout<'a>(
        &'a self,
        gitlab: &'a SavedConnection,
        project: ProjectId,
        checkout: reviewq_utils::fs::AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding, Error>>;

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>>;

    /// Opens a previously verified active GitLab connection, which keeps `discussions` for its
    /// workflow reads.
    fn review_source(
        &self,
        saved: &SavedConnection,
        lease: SourceLease,
        discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection, Error>;

    fn ticket_source(
        &self,
        saved: &SavedConnection,
        lease: SourceLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>, Error>;

    fn verify_scope<'a>(
        &'a self,
        gitlab: &'a SavedConnection,
        jira: &'a SavedConnection,
        draft: WorkspaceDraft,
    ) -> BoxFuture<'a, Result<WorkspaceScope, Error>>;
}

pub struct SavedCredentials {
    pub revision: Revision,
    pub pinned: bool,
    pub gitlab: Option<SavedConnection>,
    pub jira: Option<SavedConnection>,
    pub scope: WorkspaceScope,
}

impl SavedCredentials {
    pub fn connection(&self, provider: Provider) -> Option<&SavedConnection> {
        match provider {
            Provider::GitLab => self.gitlab.as_ref(),
            Provider::Jira => self.jira.as_ref(),
        }
    }
}

pub trait SettingsStore: Send + Sync {
    /// Private credentials are used only by the connection/projection use cases.
    fn read_credentials(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<SavedCredentials>, Error>>;

    fn reviewer_suggestions(
        &self,
        actor: Actor,
        expected: Revision,
        origin: String,
    ) -> BoxFuture<'_, Result<Vec<ReviewAuthor>, Error>>;

    fn settings(&self, actor: Actor) -> BoxFuture<'_, Result<Snapshot<Connections>, Error>>;
}

pub struct Connections {
    pub revision: Revision,
    pub gitlab: Option<ConnectionSummary>,
    pub jira: Option<ConnectionSummary>,
    pub scope: WorkspaceScope,
}

pub struct ConnectionSummary {
    pub account: VerifiedAccount,
    pub configured: bool,
}

/// What settings does: each call checks the actor, and each write the settings revision.
pub struct Settings<'a> {
    core: &'a Core,
}

impl Settings<'_> {
    /// The settings revision, which every lease on a verified connection is checked against.
    pub async fn revision(&self) -> Result<Revision, Error> {
        self.core.store().read(|db| revision(db)).await
    }

    /// The settings as they are, refused with `StaleRevision` once they moved past `expected`.
    pub async fn revision_snapshot(
        &self,
        actor: Actor,
        expected: Revision,
    ) -> Result<Snapshot<Connections>, Error> {
        let current = SettingsStore::settings(self.core, actor).await?;
        if current.value.revision != expected {
            return Err(Error::StaleRevision);
        }
        Ok(current)
    }

    /// Verifies a connection without saving it: the identity it answers for, under the cursor
    /// of the settings it was checked against.
    pub async fn test(
        &self,
        actor: Actor,
        expected: Revision,
        draft: DraftConnection,
        sources: &dyn ConnectionSources,
    ) -> Result<Snapshot<Identity>, Error> {
        let saved = self.core.read_credentials(actor.clone()).await?;
        let proof = verify_connection(sources, &saved.value, expected, draft).await?;
        let current = self.revision_snapshot(actor, expected).await?;
        Ok(Snapshot {
            value: proof.account.identity,
            cursor: current.cursor,
        })
    }

    /// Saves the settings. A workspace that only narrows the saved one, with both connections
    /// and tokens unchanged, is saved at once; anything else is verified first: both
    /// connections, the projects and boards, then the default skills.
    pub async fn save(
        &self,
        actor: Actor,
        expected: Revision,
        connections: [DraftConnection; 2],
        workspace: WorkspaceDraft,
        sources: &dyn ConnectionSources,
        skills: &NativeSkills,
    ) -> Result<Snapshot<Connections>, Error> {
        let saved = self.core.read_credentials(actor.clone()).await?;
        let [gitlab_draft, jira_draft] = connections;
        if let Some(reduced) = local_reduction(
            sources,
            &saved.value,
            expected,
            &gitlab_draft,
            &jira_draft,
            &workspace,
        )? {
            return self.reduce_workspace(actor, expected, reduced).await;
        }
        let (gitlab, jira) = tokio::try_join!(
            verify_connection(sources, &saved.value, expected, gitlab_draft),
            verify_connection(sources, &saved.value, expected, jira_draft),
        )?;
        let verified = sources.verify_scope(&gitlab, &jira, workspace).await?;
        skills.verify(&verified).await?;
        self.activate_connections(actor, expected, gitlab, jira, verified)
            .await
    }

    /// Removes the token of one connection, keeping its account. A connection with no token
    /// saved changes nothing.
    pub async fn disconnect(
        &self,
        actor: Actor,
        expected: Revision,
        provider: Provider,
    ) -> Result<Snapshot<Connections>, Error> {
        actor.require_operator()?;
        self.core
            .store()
            .write(move |tx| {
                recheck(tx, expected)?;
                if tx.execute("DELETE FROM credentials WHERE kind=?1", [kind(provider)])? == 0 {
                    return snapshot(tx, view(tx)?);
                }
                if provider == Provider::GitLab {
                    invalidate_history(tx)?;
                }
                advance(tx, expected)
            })
            .await
    }

    async fn activate_connections(
        &self,
        actor: Actor,
        expected: Revision,
        gitlab: SavedConnection,
        jira: SavedConnection,
        scope: WorkspaceScope,
    ) -> Result<Snapshot<Connections>, Error> {
        actor.require_operator()?;
        self.core
            .store()
            .write(move |tx| {
                recheck(tx, expected)?;
                if gitlab.account.connection.provider() != Provider::GitLab
                    || jira.account.connection.provider() != Provider::Jira
                {
                    return Err(Error::InvalidRequest);
                }
                let origin = gitlab.account.connection.origin().to_owned();
                let pinned = pinned(tx)?;
                let mut changed = discovery_changed(tx, &scope)?;
                for connection in [gitlab, jira] {
                    let provider = connection.account.connection.provider();
                    let prior = account(tx, provider)?;
                    let same = prior
                        .as_ref()
                        .is_some_and(|prior| prior.same_authority(&connection.account));
                    if pinned && prior.is_some() && !same {
                        return Err(Error::Conflict);
                    }
                    let secret = connection.token.as_ref().ok_or(Error::InvalidRequest)?;
                    let same_access = same
                        && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM credentials WHERE kind=?1 AND token=?2)",
                            params![kind(provider), secret.expose()],
                            |row| row.get::<_, bool>(0),
                        )?;
                    changed |= !same_access;
                    if provider == Provider::GitLab && !same_access {
                        invalidate_history(tx)?;
                    }
                    save(tx, connection)?;
                }
                commit_scope(tx, expected, &origin, scope, changed)
            })
            .await
    }

    async fn reduce_workspace(
        &self,
        actor: Actor,
        expected: Revision,
        reduced: ReducedWorkspace,
    ) -> Result<Snapshot<Connections>, Error> {
        actor.require_operator()?;
        self.core
            .store()
            .write(move |tx| {
                recheck(tx, expected)?;
                let gitlab = account(tx, Provider::GitLab)?.ok_or(Error::PreconditionFailed)?;
                let scope = reduced.into_scope();
                let changed = discovery_changed(tx, &scope)?;
                commit_scope(tx, expected, gitlab.connection.origin(), scope, changed)
            })
            .await
    }
}

impl Core {
    pub fn settings(&self) -> Settings<'_> {
        Settings { core: self }
    }
}

pub fn source_authority(
    sources: &dyn ConnectionSources,
    saved: &SavedCredentials,
    expected: Revision,
    draft: DraftConnection,
) -> Result<ConnectionAuthority, Error> {
    if saved.revision != expected {
        return Err(Error::StaleRevision);
    }
    let connection = sources.normalize(draft.connection)?;
    let prior = saved.connection(connection.provider());
    if saved.pinned
        && prior.is_some_and(|prior| prior.account.connection.origin() != connection.origin())
    {
        return Err(Error::Conflict);
    }
    let pin = saved.pinned || matches!(&draft.token, TokenChange::Keep);
    let token = match draft.token {
        TokenChange::Replace(value) => value,
        TokenChange::Keep => prior
            .filter(|prior| prior.account.connection == connection)
            .and_then(|prior| prior.token.clone())
            .ok_or(Error::PreconditionFailed)?,
    };
    Ok(ConnectionAuthority {
        connection,
        token,
        pinned_account: prior.filter(|_| pin).map(|prior| prior.account.clone()),
    })
}

pub async fn verify_connection(
    sources: &dyn ConnectionSources,
    saved: &SavedCredentials,
    expected: Revision,
    draft: DraftConnection,
) -> Result<SavedConnection, Error> {
    let authority = source_authority(sources, saved, expected, draft)?;
    let token = authority.token.clone();
    let verified = sources.verify(authority).await?;
    if saved.pinned
        && saved
            .connection(verified.connection.provider())
            .is_some_and(|prior| !prior.account.same_authority(&verified))
    {
        return Err(Error::Conflict);
    }
    Ok(SavedConnection {
        account: verified,
        token: Some(token),
    })
}

/// The settings revision, which guards every settings write and which other features compare
/// with the revision their work was checked against.
pub(crate) fn revision(db: &Database) -> Result<Revision, Error> {
    let value = db.query_row(
        "SELECT revision FROM settings_revision WHERE singleton=1",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    Revision::try_from(value).map_err(|_| Error::Internal)
}

/// Refuses with `StaleRevision` once the settings moved past `expected`.
pub(crate) fn recheck(db: &Database, expected: Revision) -> Result<(), Error> {
    if revision(db)? != expected {
        return Err(Error::StaleRevision);
    }
    Ok(())
}

fn invalidate_history(db: &Database) -> Result<(), Error> {
    db.execute(
        "UPDATE source_history_projects SET valid=0 WHERE valid<>0",
        [],
    )?;
    Ok(())
}

fn commit_scope(
    tx: &mut WriteTransaction<'_>,
    expected: Revision,
    origin: &str,
    scope: WorkspaceScope,
    changed: bool,
) -> Result<Snapshot<Connections>, Error> {
    if changed {
        retain_current_tickets(tx, None)?;
        tx.execute_batch(
            "DELETE FROM review_discoveries; DELETE FROM scoped_issues; DELETE FROM scoped_sprints;",
        )?;
        events::record(tx, &[ResourceKey::Ticket(None)])?;
    }
    replace(tx, origin, scope)?;
    advance(tx, expected)
}

fn advance(
    tx: &mut WriteTransaction<'_>,
    expected: Revision,
) -> Result<Snapshot<Connections>, Error> {
    let next = expected.checked_add(1).ok_or(Error::Internal)?;
    tx.execute(
        "UPDATE settings_revision SET revision=?1 WHERE singleton=1",
        [next.as_sqlite_integer()],
    )?;
    advance_queue(tx)?;
    events::record(tx, &[ResourceKey::Settings, ResourceKey::Queue])?;
    snapshot(tx, view(tx)?)
}
