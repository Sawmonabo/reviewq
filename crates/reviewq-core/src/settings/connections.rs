//! The saved connections and their tokens: reading and saving them under the settings revision,
//! choosing which saved token a draft may reuse, and the settings view the page shows.

use reviewq_protocol::api::settings as dto;
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::ids::numbers::Revision;
use rusqlite::{Connection as Database, OptionalExtension, params};

use super::Settings;
use super::active::RuntimeSources;
use super::scope::{JiraTokenType, Provider};
use super::workspace::{self, WorkspaceScope};
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::connections::{
    Connection, ConnectionAuthority, DraftConnection, Identity, SavedConnection, SecretToken,
    VerifiedAccount,
};
use crate::{Error, settings};

/// The connection kinds in the order rows are kept: the Git hosting connection, then the issue
/// tracker connection.
const KINDS: [Provider; 2] = [Provider::GitLab, Provider::Jira];

pub enum TokenChange {
    Keep,
    Replace(SecretToken),
}

/// The saved connections with their tokens, read under one settings revision.
pub struct SavedConnections {
    pub revision: Revision,
    pub pinned: bool,
    /// The Git hosting connection, then the issue tracker connection.
    pub by_kind: [Option<SavedConnection>; 2],
    pub scope: WorkspaceScope,
}

impl SavedConnections {
    pub fn get(&self, provider: Provider) -> Option<&SavedConnection> {
        self.by_kind[slot(provider)].as_ref()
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
        view(self.stored(actor).await?)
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
                        by_kind: [saved(db, KINDS[0])?, saved(db, KINDS[1])?],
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
    sources: &RuntimeSources,
    saved: &SavedConnections,
    expected: Revision,
    draft: DraftConnection,
) -> Result<ConnectionAuthority, Error> {
    if saved.revision != expected {
        return Err(Error::StaleRevision);
    }
    let connection = sources.normalize(draft.connection)?;
    let prior = saved.get(connection.provider());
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

/// Verifies a draft with its provider. While reviews are kept, the account must stay the one
/// already saved.
pub(super) async fn verify_connection(
    sources: &RuntimeSources,
    saved: &SavedConnections,
    expected: Revision,
    draft: DraftConnection,
) -> Result<SavedConnection, Error> {
    let authority = source_authority(sources, saved, expected, draft)?;
    let token = authority.token.clone();
    let verified = sources.verify(authority).await?;
    if saved.pinned
        && saved
            .get(verified.connection.provider())
            .is_some_and(|prior| !prior.account.same_authority(&verified))
    {
        return Err(Error::Conflict);
    }
    Ok(SavedConnection {
        account: verified,
        token: Some(token),
    })
}

/// A drafted connection from the request, refused when it is not the one `provider` names.
pub(super) fn draft(
    provider_value: dto::Provider,
    input: dto::ConnectionDraft,
    token: dto::TokenInput,
) -> Result<DraftConnection, Error> {
    let connection = match input {
        dto::ConnectionDraft::Gitlab(value) => Connection::GitLab {
            origin: value.origin,
        },
        dto::ConnectionDraft::Jira(value) => Connection::Jira {
            site: value.site,
            email: value.email,
            token_type: match value.token_type {
                dto::TokenType::Scoped => JiraTokenType::Scoped,
                dto::TokenType::Unscoped => JiraTokenType::Unscoped,
            },
        },
    };
    if connection.provider() != provider(provider_value) {
        return Err(Error::InvalidRequest);
    }
    let token = match token {
        dto::TokenInput::Keep => TokenChange::Keep,
        dto::TokenInput::Replace { value } => TokenChange::Replace(SecretToken::new(value)?),
    };
    Ok(DraftConnection { connection, token })
}

pub(super) fn provider(value: dto::Provider) -> Provider {
    match value {
        dto::Provider::Gitlab => Provider::GitLab,
        dto::Provider::Jira => Provider::Jira,
    }
}

/// The settings view the page shows, from one read of the saved settings.
pub(super) fn view(snapshot: Snapshot<Connections>) -> Result<Snapshot<dto::SettingsView>, Error> {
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
    let gitlab = match git_hosting {
        Some(summary) => {
            let Connection::GitLab { origin } = summary.account.connection else {
                return Err(Error::Internal);
            };
            dto::GitlabConnection {
                origin: Some(origin),
                configured: summary.configured,
                identity: Some(identity(summary.account.identity)?),
            }
        }
        None => dto::GitlabConnection::default(),
    };
    let jira = match issue_tracker {
        Some(summary) => {
            let Connection::Jira {
                site,
                email,
                token_type,
            } = summary.account.connection
            else {
                return Err(Error::Internal);
            };
            let token_type = match token_type {
                JiraTokenType::Scoped => dto::TokenType::Scoped,
                JiraTokenType::Unscoped => dto::TokenType::Unscoped,
            };
            dto::JiraConnection {
                site: Some(site),
                email: Some(email),
                token_type: Some(token_type),
                configured: summary.configured,
                identity: Some(identity(summary.account.identity)?),
            }
        }
        None => dto::JiraConnection::default(),
    };
    Ok(Snapshot {
        value: dto::SettingsView {
            settings_revision: revision,
            mode,
            connections: dto::Connections { gitlab, jira },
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
            additional_reviewer_ids: workspace::number_dtos(scope.additional_reviewers)?,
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

pub(super) fn account(db: &Database, provider: Provider) -> Result<Option<VerifiedAccount>, Error> {
    let mut query = db.prepare_cached(
        "SELECT origin,json_extract(fields,'$.email'),json_extract(fields,'$.token_type'),tenant,
            identity_id,identity_label,provider
         FROM connections WHERE kind=?1",
    )?;
    let mut rows = query.query([kind(provider)])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if row.get_ref(6)?.as_str().map_err(|_| Error::Internal)? != label(provider) {
        return Err(Error::Internal);
    }
    let origin = row.get(0)?;
    let connection = match provider {
        Provider::GitLab => Connection::GitLab { origin },
        Provider::Jira => Connection::Jira {
            site: origin,
            email: row.get(1)?,
            token_type: match row.get::<_, String>(2)?.as_str() {
                "scoped" => JiraTokenType::Scoped,
                "unscoped" => JiraTokenType::Unscoped,
                _ => return Err(Error::Internal),
            },
        },
    };
    Ok(Some(VerifiedAccount {
        connection,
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
        by_kind: [summary(db, KINDS[0])?, summary(db, KINDS[1])?],
        scope: workspace::read(db)?,
    })
}

pub(super) fn save(db: &Database, connection: SavedConnection) -> Result<(), Error> {
    let account = connection.account;
    let token = connection.token.ok_or(Error::InvalidRequest)?;
    let provider = account.connection.provider();
    let (email, token_type) = match &account.connection {
        Connection::GitLab { .. } => (None, None),
        Connection::Jira {
            email, token_type, ..
        } => (
            Some(email.as_str()),
            Some(match token_type {
                JiraTokenType::Scoped => "scoped",
                JiraTokenType::Unscoped => "unscoped",
            }),
        ),
    };
    db.execute(
        "INSERT INTO connections(kind,provider,origin,identity_id,identity_label,tenant,fields)
        VALUES(?1,?2,?3,?4,?5,?6,
            CASE WHEN ?7 IS NULL THEN '{}' ELSE json_object('email',?7,'token_type',?8) END)
        ON CONFLICT(kind) DO UPDATE SET provider=excluded.provider,origin=excluded.origin,
            identity_id=excluded.identity_id,identity_label=excluded.identity_label,
            tenant=excluded.tenant,fields=excluded.fields",
        params![
            kind(provider),
            label(provider),
            account.connection.origin(),
            account.identity.id,
            account.identity.label,
            account.tenant,
            email,
            token_type
        ],
    )?;
    db.execute(
        "INSERT INTO credentials(kind,token) VALUES(?1,?2)
        ON CONFLICT(kind) DO UPDATE SET token=excluded.token",
        params![kind(provider), token.expose()],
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

/// The connection kind a provider's row is saved under.
pub(super) fn kind(provider: Provider) -> &'static str {
    match provider {
        Provider::GitLab => "git_hosting",
        Provider::Jira => "issue_tracker",
    }
}

fn saved(db: &Database, provider: Provider) -> Result<Option<SavedConnection>, Error> {
    let Some(account) = account(db, provider)? else {
        return Ok(None);
    };
    let token = db
        .query_row(
            "SELECT token FROM credentials WHERE kind=?1",
            [kind(provider)],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(SecretToken::new)
        .transpose()
        .map_err(|_| Error::Internal)?;
    Ok(Some(SavedConnection { account, token }))
}

fn summary(db: &Database, provider: Provider) -> Result<Option<ConnectionSummary>, Error> {
    let Some(account) = account(db, provider)? else {
        return Ok(None);
    };
    let configured = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM credentials WHERE kind=?1)",
        [kind(provider)],
        |row| row.get(0),
    )?;
    Ok(Some(ConnectionSummary {
        account,
        configured,
    }))
}

/// The provider name stored beside a connection's kind.
fn label(provider: Provider) -> &'static str {
    match provider {
        Provider::GitLab => "gitlab",
        Provider::Jira => "jira",
    }
}

/// The place of a provider's connection kind in `by_kind`.
fn slot(provider: Provider) -> usize {
    match provider {
        Provider::GitLab => 0,
        Provider::Jira => 1,
    }
}
