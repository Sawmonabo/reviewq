//! The saved connections and their tokens: reading and saving them under the settings revision,
//! choosing which saved token a draft may reuse, and the settings view the page shows.

use std::collections::BTreeMap;

use reviewq_protocol::api::settings::{self as dto, ConnectionKind};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ProviderId, ResourceId};
use rusqlite::{Connection as Database, OptionalExtension, params};

use super::Settings;
use super::active::{kind_of, normalize, verify};
use super::fields;
use super::workspace::{self, WorkspaceScope};
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::Registries;
use crate::providers::connections::{
    Connection, ConnectionAuthority, DraftConnection, Identity, SavedConnection, SecretToken,
    TokenChange, VerifiedAccount,
};
use crate::{Core, Error, settings};

/// The saved connections with their tokens, read under one settings revision.
pub struct SavedConnections {
    pub revision: Revision,
    pub pinned: bool,
    /// The Git hosting connection, then the issue tracker connection.
    pub by_kind: [Option<SavedConnection>; 2],
    pub scope: WorkspaceScope,
}

impl SavedConnections {
    pub fn get(&self, kind: ConnectionKind) -> Option<&SavedConnection> {
        self.by_kind[slot(kind)].as_ref()
    }
}

/// The saved settings without their tokens, as one read sees them.
pub struct Connections {
    pub revision: Revision,
    /// The Git hosting connection, then the issue tracker connection.
    pub by_kind: [Option<ConnectionSummary>; 2],
    pub scope: WorkspaceScope,
}

pub struct ConnectionSummary {
    pub account: VerifiedAccount,
    pub configured: bool,
}

impl Settings<'_> {
    /// The settings as the page shows them: accounts without tokens, and the workspace.
    pub async fn read(&self, actor: Actor) -> Result<Snapshot<dto::SettingsView>, Error> {
        view(self.core.providers()?, self.stored(actor).await?)
    }

    /// The saved connections with their private tokens, for the connection use cases only.
    pub(super) async fn read_credentials(
        &self,
        actor: Actor,
    ) -> Result<Snapshot<SavedConnections>, Error> {
        actor.require_operator()?;
        self.core
            .store()
            .read(|db| {
                snapshot(
                    db,
                    SavedConnections {
                        revision: settings::revision(db)?,
                        pinned: pinned(db)?,
                        by_kind: [
                            saved(db, ConnectionKind::GitHosting)?,
                            saved(db, ConnectionKind::IssueTracker)?,
                        ],
                        scope: workspace::read(db)?,
                    },
                )
            })
            .await
    }

    /// The saved settings without their tokens.
    pub(super) async fn stored(&self, actor: Actor) -> Result<Snapshot<Connections>, Error> {
        actor.require_operator()?;
        self.core
            .store()
            .read(|db| snapshot(db, stored_view(db)?))
            .await
    }
}

/// The token a draft goes on with: a new one, or the saved one when the draft keeps it for the
/// same connection. Refuses a stale revision, and an origin change while reviews are kept.
pub(super) fn source_authority(
    core: &Core,
    saved: &SavedConnections,
    expected: Revision,
    draft: DraftConnection,
) -> Result<ConnectionAuthority, Error> {
    if saved.revision != expected {
        return Err(Error::StaleRevision);
    }
    let connection = normalize(core, draft.connection)?;
    let prior = saved.get(kind_of(core, &connection.provider)?);
    if saved.pinned
        && prior.is_some_and(|prior| prior.account.connection.origin != connection.origin)
    {
        return Err(Error::Conflict);
    }
    let pin = saved.pinned || matches!(&draft.token, TokenChange::Keep);
    let token = match draft.token {
        TokenChange::Replace(value) => value,
        TokenChange::Keep => prior
            .filter(|prior| prior.account.connection.holds(&connection))
            .and_then(|prior| prior.token.clone())
            .ok_or(Error::PreconditionFailed)?,
    };
    Ok(ConnectionAuthority {
        connection,
        token,
        pinned_account: prior.filter(|_| pin).map(|prior| prior.account.clone()),
    })
}

/// Verifies a draft with its provider. While reviews are kept, the account must stay the one
/// already saved.
pub(super) async fn verify_connection(
    core: &Core,
    saved: &SavedConnections,
    expected: Revision,
    draft: DraftConnection,
) -> Result<SavedConnection, Error> {
    let authority = source_authority(core, saved, expected, draft)?;
    let token = authority.token.clone();
    let verified = verify(core, authority).await?;
    if saved.pinned
        && saved
            .get(kind_of(core, &verified.connection.provider)?)
            .is_some_and(|prior| !prior.account.same_authority(&verified))
    {
        return Err(Error::Conflict);
    }
    Ok(SavedConnection {
        account: verified,
        token: Some(token),
    })
}

/// The drafted connections of a save, the Git hosting one first, each with its token: one
/// connection of each kind, and a token for each connection and no other. `InvalidRequest`
/// otherwise, or when a connection's values do not fit the fields its provider declares.
pub(super) fn drafts(
    registries: &Registries,
    connections: Vec<dto::ConnectionDraft>,
    mut tokens: BTreeMap<ProviderId, dto::TokenInput>,
) -> Result<[(Connection, dto::TokenInput); 2], Error> {
    let mut by_kind = [None, None];
    for draft in connections {
        let token = tokens
            .remove(&draft.provider)
            .ok_or(Error::InvalidRequest)?;
        let (kind, connection) = fields::connection(registries, draft.provider, draft.values)?;
        if by_kind[slot(kind)].replace((connection, token)).is_some() {
            return Err(Error::InvalidRequest);
        }
    }
    let [Some(git_hosting), Some(issue_tracker)] = by_kind else {
        return Err(Error::InvalidRequest);
    };
    if !tokens.is_empty() {
        return Err(Error::InvalidRequest);
    }
    Ok([git_hosting, issue_tracker])
}

/// A drafted connection with the token it goes on with.
pub(super) fn draft(
    connection: Connection,
    token: dto::TokenInput,
) -> Result<DraftConnection, Error> {
    Ok(DraftConnection {
        connection,
        token: fields::token(token)?,
    })
}

/// The settings view the page shows, from one read of the saved settings: each kind's saved
/// connection, or the provider of a kind with none saved.
pub(super) fn view(
    registries: &Registries,
    snapshot: Snapshot<Connections>,
) -> Result<Snapshot<dto::SettingsView>, Error> {
    let Connections {
        revision,
        by_kind: [git_hosting, issue_tracker],
        scope,
    } = snapshot.value;
    let mode = if git_hosting.is_none() && issue_tracker.is_none() {
        dto::ConnectionsState::Setup
    } else if git_hosting.as_ref().is_some_and(|view| view.configured)
        && issue_tracker.as_ref().is_some_and(|view| view.configured)
    {
        dto::ConnectionsState::Connected
    } else {
        dto::ConnectionsState::Disconnected
    };
    let mut connections = Vec::with_capacity(2);
    for (kind, saved) in ConnectionKind::ALL.iter().zip([git_hosting, issue_tracker]) {
        let view = match saved {
            Some(summary) => {
                let fields = match kind {
                    ConnectionKind::GitHosting => registries
                        .git_hosting()
                        .get(&summary.account.connection.provider)
                        .map(|provider| provider.descriptor().fields),
                    ConnectionKind::IssueTracker => registries
                        .issue_trackers()
                        .get(&summary.account.connection.provider)
                        .map(|provider| provider.descriptor().fields),
                }
                .map_err(|_| Error::Internal)?;
                dto::ConnectionView {
                    values: fields::values(fields, &summary.account.connection)?,
                    provider: summary.account.connection.provider,
                    kind: *kind,
                    configured: summary.configured,
                    identity: Some(identity(summary.account.identity)?),
                }
            }
            None => {
                let id = match kind {
                    ConnectionKind::GitHosting => registries
                        .git_hosting()
                        .iter()
                        .next()
                        .map(|provider| provider.descriptor().id),
                    ConnectionKind::IssueTracker => registries
                        .issue_trackers()
                        .iter()
                        .next()
                        .map(|provider| provider.descriptor().id),
                };
                let Some(id) = id else {
                    continue;
                };
                dto::ConnectionView {
                    provider: ProviderId::new(id).map_err(|_| Error::Internal)?,
                    kind: *kind,
                    values: BTreeMap::new(),
                    configured: false,
                    identity: None,
                }
            }
        };
        connections.push(view);
    }
    let agents = registries.agents();
    if scope
        .repositories
        .iter()
        .flat_map(|repository| repository.default_skills.keys())
        .any(|agent| agents.get(agent).is_err())
    {
        return Err(Error::Internal);
    }
    Ok(Snapshot {
        value: dto::SettingsView {
            settings_revision: revision,
            mode,
            connections,
            boards: scope
                .boards
                .into_iter()
                .map(workspace::board)
                .collect::<Result<_, _>>()?,
            repositories: scope
                .repositories
                .into_iter()
                .map(workspace::repo)
                .collect::<Result<_, _>>()?,
            additional_reviewer_ids: workspace::resource_ids(&scope.additional_reviewers)?,
        },
        cursor: snapshot.cursor,
    })
}

pub(super) fn identity(value: Identity) -> Result<dto::Identity, Error> {
    Ok(dto::Identity {
        id: resource(value.id)?,
        label: value.label,
    })
}

pub(super) fn resource(value: String) -> Result<ResourceId, Error> {
    ResourceId::new(&value).map_err(|_| Error::Internal)
}

/// The saved account of the connection of `kind`. Its fields are a JSON object of text values.
pub(super) fn account(
    db: &Database,
    kind: ConnectionKind,
) -> Result<Option<VerifiedAccount>, Error> {
    let mut query = db.prepare_cached(
        "SELECT provider,origin,fields,tenant,identity_id,identity_label
         FROM connections WHERE kind=?1",
    )?;
    let mut rows = query.query([kind.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let provider = ProviderId::new(row.get_ref(0)?.as_str().map_err(|_| Error::Internal)?)
        .map_err(|_| Error::Internal)?;
    let fields = serde_json::from_str(row.get_ref(2)?.as_str().map_err(|_| Error::Internal)?)
        .map_err(|_| Error::Internal)?;
    Ok(Some(VerifiedAccount {
        connection: Connection {
            provider,
            origin: row.get(1)?,
            fields,
        },
        tenant: row.get(3)?,
        identity: Identity {
            id: row.get(4)?,
            label: row.get(5)?,
        },
    }))
}

/// The saved settings without their tokens.
pub(super) fn stored_view(db: &Database) -> Result<Connections, Error> {
    Ok(Connections {
        revision: settings::revision(db)?,
        by_kind: [
            summary(db, ConnectionKind::GitHosting)?,
            summary(db, ConnectionKind::IssueTracker)?,
        ],
        scope: workspace::read(db)?,
    })
}

/// Saves `connection` and its token as the connection of `kind`.
pub(super) fn save(
    db: &Database,
    kind: ConnectionKind,
    connection: SavedConnection,
) -> Result<(), Error> {
    let account = connection.account;
    let token = connection.token.ok_or(Error::InvalidRequest)?;
    let fields = serde_json::to_string(&account.connection.fields).map_err(|_| Error::Internal)?;
    db.execute(
        "INSERT INTO connections(kind,provider,origin,identity_id,identity_label,tenant,fields)
        VALUES(?1,?2,?3,?4,?5,?6,?7)
        ON CONFLICT(kind) DO UPDATE SET provider=excluded.provider,origin=excluded.origin,
            identity_id=excluded.identity_id,identity_label=excluded.identity_label,
            tenant=excluded.tenant,fields=excluded.fields",
        params![
            kind.as_str(),
            account.connection.provider.as_str(),
            account.connection.origin,
            account.identity.id,
            account.identity.label,
            account.tenant,
            fields
        ],
    )?;
    db.execute(
        "INSERT INTO credentials(kind,token) VALUES(?1,?2)
        ON CONFLICT(kind) DO UPDATE SET token=excluded.token",
        params![kind.as_str(), token.expose()],
    )?;
    Ok(())
}

pub(super) fn pinned(db: &Database) -> Result<bool, Error> {
    Ok(
        db.query_row("SELECT EXISTS(SELECT 1 FROM retained_reviews)", [], |row| {
            row.get(0)
        })?,
    )
}

fn saved(db: &Database, kind: ConnectionKind) -> Result<Option<SavedConnection>, Error> {
    let Some(account) = account(db, kind)? else {
        return Ok(None);
    };
    let token = db
        .query_row(
            "SELECT token FROM credentials WHERE kind=?1",
            [kind.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(SecretToken::new)
        .transpose()
        .map_err(|_| Error::Internal)?;
    Ok(Some(SavedConnection { account, token }))
}

fn summary(db: &Database, kind: ConnectionKind) -> Result<Option<ConnectionSummary>, Error> {
    let Some(account) = account(db, kind)? else {
        return Ok(None);
    };
    let configured = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM credentials WHERE kind=?1)",
        [kind.as_str()],
        |row| row.get(0),
    )?;
    Ok(Some(ConnectionSummary {
        account,
        configured,
    }))
}

/// The place of a connection kind in `by_kind`.
fn slot(kind: ConnectionKind) -> usize {
    match kind {
        ConnectionKind::GitHosting => 0,
        ConnectionKind::IssueTracker => 1,
    }
}
