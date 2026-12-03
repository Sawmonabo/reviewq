//! Settings: the saved connections and their tokens, the workspace, the local checkout and the
//! settings revision every write is checked against; testing, saving and disconnecting.

use reviewq_protocol::api::settings::{self as dto, ConnectionKind};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_store::{Schema, WriteTransaction};
use rusqlite::{Connection as Database, params};

use crate::actor::Actor;
use crate::events::{self, Snapshot, snapshot};
use crate::providers::Registries;
use crate::providers::connections::SavedConnection;
use crate::settings::active::kind_of;
use crate::settings::connections::{
    account, draft, drafts, identity, pinned, save, stored_view, verify_connection, view,
};
use crate::settings::skills::verify_skills;
use crate::settings::workspace::{
    ReducedWorkspace, WorkspaceScope, discovery_changed, local_reduction, replace, verify_workspace,
};
use crate::{Core, Error, queue};

pub use active::{ActiveConnections, ConnectionLease, provider_ids};
pub(crate) use active::{State, git_hosting, issue_tracker};
pub use checkout::read_checkout;
pub use connections::{ConnectionSummary, Connections, SavedConnections};
pub use skills::Skill;

mod active;
mod catalog;
mod checkout;
mod connections;
mod fields;
mod skills;
pub mod workspace;

/// The settings tables: connections and their tokens, the workspace, and the settings revision.
pub(crate) const SCHEMA: Schema = Schema::new("settings", &[include_str!("settings/tables.sql")]);

/// What settings does: each call checks the actor, and each write the settings revision.
pub struct Settings<'a> {
    core: &'a Core,
}

/// Settings a save has stored. The caller wakes the queue's refresh before it asks for the
/// reply, so a save wakes it even when the reply cannot be built.
pub struct Saved<'a>(Snapshot<Connections>, &'a Registries);

impl Saved<'_> {
    /// The stored settings as the API shows them.
    pub fn view(self) -> Result<Snapshot<dto::SettingsView>, Error> {
        view(self.1, self.0)
    }
}

impl<'a> Settings<'a> {
    /// The settings revision, which every lease on a verified connection is checked against.
    pub async fn revision(&self) -> Result<Revision, Error> {
        self.core.store().read(|db| revision(db)).await
    }

    /// The settings as they are, refused with `StaleRevision` once they moved past `expected`.
    async fn revision_snapshot(
        &self,
        actor: Actor,
        expected: Revision,
    ) -> Result<Snapshot<Connections>, Error> {
        let current = self.stored(actor).await?;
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
        request: dto::TestConnection,
    ) -> Result<Snapshot<dto::VerifiedConnection>, Error> {
        let expected = request.expected_revision;
        let (_, connection) = fields::connection(
            self.core.providers()?,
            request.provider.clone(),
            request.values,
        )?;
        let draft = draft(connection, request.token)?;
        let saved = self.read_credentials(actor.clone()).await?;
        let proof = verify_connection(self.core, &saved.value, expected, draft).await?;
        let current = self.revision_snapshot(actor, expected).await?;
        Ok(Snapshot {
            value: dto::VerifiedConnection {
                provider: request.provider,
                identity: identity(proof.account.identity)?,
            },
            cursor: current.cursor,
        })
    }

    /// Saves the settings. A workspace that only narrows the saved one, with both connections
    /// and tokens unchanged, is saved at once; anything else is verified first: both
    /// connections, the projects and boards, then the default skills.
    pub async fn save(&self, actor: Actor, request: dto::SaveSettings) -> Result<Saved<'a>, Error> {
        let expected = request.expected_revision;
        let registries = self.core.providers()?;
        let [git_hosting, issue_tracker] =
            drafts(registries, request.draft.connections, request.tokens)?;
        let workspace = workspace::draft(
            provider_ids(self.core)?,
            registries.agents(),
            request.draft.boards,
            request.draft.repositories,
            request.draft.additional_reviewer_ids,
        )?;
        let connections = [
            draft(git_hosting.0, git_hosting.1)?,
            draft(issue_tracker.0, issue_tracker.1)?,
        ];
        let saved = self.read_credentials(actor.clone()).await?;
        if let Some(reduced) =
            local_reduction(self.core, &saved.value, expected, &connections, &workspace)?
        {
            let reduced = self.reduce_workspace(actor, expected, reduced).await?;
            return Ok(Saved(reduced, registries));
        }
        let [git_hosting, issue_tracker] = connections;
        let (git_hosting, issue_tracker) = tokio::try_join!(
            verify_connection(self.core, &saved.value, expected, git_hosting),
            verify_connection(self.core, &saved.value, expected, issue_tracker),
        )?;
        let verified = verify_workspace(self.core, &git_hosting, &issue_tracker, workspace).await?;
        verify_skills(registries.agents(), &verified).await?;
        let stored = self
            .activate_connections(actor, expected, git_hosting, issue_tracker, verified)
            .await?;
        Ok(Saved(stored, registries))
    }

    /// Removes the token of one connection, keeping its account. A connection with no token
    /// saved changes nothing.
    pub async fn disconnect(
        &self,
        actor: Actor,
        request: dto::Disconnect,
    ) -> Result<Snapshot<dto::SettingsView>, Error> {
        let expected = request.expected_revision;
        let kind = kind_of(self.core, &request.provider)?;
        actor.require_operator()?;
        let stored = self
            .core
            .store()
            .write(move |tx| {
                recheck(tx, expected)?;
                if tx.execute("DELETE FROM credentials WHERE kind=?1", [kind.as_str()])? == 0 {
                    return snapshot(tx, stored_view(tx)?);
                }
                if kind == ConnectionKind::GitHosting {
                    queue::invalidate_history(tx)?;
                }
                advance(tx, expected)
            })
            .await?;
        view(self.core.providers()?, stored)
    }

    async fn activate_connections(
        &self,
        actor: Actor,
        expected: Revision,
        git_hosting: SavedConnection,
        issue_tracker: SavedConnection,
        scope: WorkspaceScope,
    ) -> Result<Snapshot<Connections>, Error> {
        actor.require_operator()?;
        if kind_of(self.core, &git_hosting.account.connection.provider)?
            != ConnectionKind::GitHosting
            || kind_of(self.core, &issue_tracker.account.connection.provider)?
                != ConnectionKind::IssueTracker
        {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .write(move |tx| {
                recheck(tx, expected)?;
                let origin = git_hosting.account.connection.origin.clone();
                let pinned = pinned(tx)?;
                let mut changed = discovery_changed(tx, &scope)?;
                for (kind, connection) in
                    ConnectionKind::ALL.iter().zip([git_hosting, issue_tracker])
                {
                    let kind = *kind;
                    let prior = account(tx, kind)?;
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
                            params![kind.as_str(), secret.expose()],
                            |row| row.get::<_, bool>(0),
                        )?;
                    changed |= !same_access;
                    if kind == ConnectionKind::GitHosting && !same_access {
                        queue::invalidate_history(tx)?;
                    }
                    save(tx, kind, connection)?;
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
                let git_hosting =
                    account(tx, ConnectionKind::GitHosting)?.ok_or(Error::PreconditionFailed)?;
                let scope = reduced.into_scope();
                let changed = discovery_changed(tx, &scope)?;
                commit_scope(tx, expected, &git_hosting.connection.origin, scope, changed)
            })
            .await
    }
}

impl Core {
    pub fn settings(&self) -> Settings<'_> {
        Settings { core: self }
    }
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

fn commit_scope(
    tx: &mut WriteTransaction<'_>,
    expected: Revision,
    origin: &str,
    scope: WorkspaceScope,
    changed: bool,
) -> Result<Snapshot<Connections>, Error> {
    if changed {
        queue::forget_scope(tx)?;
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
    queue::advance(tx)?;
    events::record(tx, &[ResourceKey::Settings, ResourceKey::Queue])?;
    snapshot(tx, stored_view(tx)?)
}
