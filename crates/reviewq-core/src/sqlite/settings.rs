//! Settings projection and private credential reads under the same revision fence.

use std::collections::HashSet;

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_store::WriteTransaction;
use rusqlite::{Connection as Database, OptionalExtension, params};

use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::providers::connections::{
    Connection, Identity, SavedConnection, SecretToken, VerifiedAccount,
};
use crate::queue::ReviewAuthor;
use crate::settings::scope::{JiraTokenType, Provider, WorkspaceScope};
use crate::settings::{
    ConnectionSummary, Connections, ReducedWorkspace, SavedCredentials, SettingsStore,
};
use crate::sqlite::workspace::{advance_queue, settings_revision};

mod scope;

const REVIEWER_SUGGESTIONS: usize = 20;
const RECENT_REVIEWS: u32 = 256;

impl SettingsStore for Core {
    fn preference_revision(&self) -> BoxFuture<'_, Result<Revision, Error>> {
        Box::pin(async move { self.store().read(|db| settings_revision(db)).await })
    }

    fn read_credentials(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<SavedCredentials>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .read(|db| {
                    snapshot(
                        db,
                        SavedCredentials {
                            revision: settings_revision(db)?,
                            pinned: pinned(db)?,
                            gitlab: saved(db, Provider::GitLab)?,
                            jira: saved(db, Provider::Jira)?,
                            scope: scope::read(db)?,
                        },
                    )
                })
                .await
        })
    }

    fn settings(&self, actor: Actor) -> BoxFuture<'_, Result<Snapshot<Connections>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().read(|db| snapshot(db, view(db)?)).await
        })
    }

    fn reviewer_suggestions(
        &self,
        actor: Actor,
        expected: Revision,
        origin: String,
    ) -> BoxFuture<'_, Result<Vec<ReviewAuthor>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().read(move |db| {
                recheck(db, expected)?;
                let mut statement = db.prepare_cached(
                    "SELECT r.author_id, r.author_username
                     FROM reviews r JOIN configured_projects p USING (origin, project_id)
                     JOIN settings s ON s.provider='gitlab' AND s.origin=r.origin
                     JOIN credentials c ON c.provider=s.provider
                     WHERE r.origin=?1 AND r.author_id<>CAST(s.identity_id AS INTEGER)
                       AND NOT EXISTS (SELECT 1 FROM settings_reviewers u WHERE u.reviewer_id=r.author_id)
                       AND (EXISTS (SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
                            OR EXISTS (SELECT 1 FROM retained_reviews v WHERE v.review_id=r.review_id))
                     ORDER BY r.updated_at_ms DESC,r.review_id DESC LIMIT ?2",
                )?;
                let mut rows = statement.query(params![origin, RECENT_REVIEWS])?;
                let mut seen = HashSet::new();
                let mut authors = Vec::new();
                while authors.len() < REVIEWER_SUGGESTIONS {
                    let Some(row) = rows.next()? else { break };
                    let id = u64::try_from(row.get::<_, i64>(0)?).map_err(|_| Error::Internal)?;
                    if seen.insert(id) {
                        authors.push(ReviewAuthor { id, username: row.get(1)? });
                    }
                }
                Ok(authors)
            })
            .await
        })
    }

    fn activate_connections(
        &self,
        actor: Actor,
        expected: Revision,
        gitlab: SavedConnection,
        jira: SavedConnection,
        scope: WorkspaceScope,
    ) -> BoxFuture<'_, Result<Snapshot<Connections>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .write(move |tx| {
                    recheck(tx, expected)?;
                    if gitlab.account.connection.provider() != Provider::GitLab
                        || jira.account.connection.provider() != Provider::Jira
                    {
                        return Err(Error::InvalidRequest);
                    }
                    let origin = gitlab.account.connection.origin().to_owned();
                    let pinned = pinned(tx)?;
                    let mut changed = scope::discovery_changed(tx, &scope)?;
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
                        let same_access = same && tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM credentials WHERE provider=?1 AND token=?2)",
                        params![label(provider), secret.expose()],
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
        })
    }

    fn reduce_workspace(
        &self,
        actor: Actor,
        expected: Revision,
        reduced: ReducedWorkspace,
    ) -> BoxFuture<'_, Result<Snapshot<Connections>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .write(move |tx| {
                    recheck(tx, expected)?;
                    let gitlab = account(tx, Provider::GitLab)?.ok_or(Error::PreconditionFailed)?;
                    let scope = reduced.into_scope();
                    let changed = scope::discovery_changed(tx, &scope)?;
                    commit_scope(tx, expected, gitlab.connection.origin(), scope, changed)
                })
                .await
        })
    }

    fn disconnect(
        &self,
        actor: Actor,
        expected: Revision,
        provider: Provider,
    ) -> BoxFuture<'_, Result<Snapshot<Connections>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .write(move |tx| {
                    recheck(tx, expected)?;
                    if tx.execute(
                        "DELETE FROM credentials WHERE provider=?1",
                        [label(provider)],
                    )? == 0
                    {
                        return snapshot(tx, view(tx)?);
                    }
                    if provider == Provider::GitLab {
                        invalidate_history(tx)?;
                    }
                    advance(tx, expected)
                })
                .await
        })
    }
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
        crate::sqlite::queue::tracking::retain_current_tickets(tx, None)?;
        tx.execute_batch("DELETE FROM review_discoveries; DELETE FROM scoped_issues; DELETE FROM scoped_sprints;")?;
        crate::events::record(tx, &[ResourceKey::Ticket(None)])?;
    }
    scope::replace(tx, origin, scope)?;
    advance(tx, expected)
}

fn account(db: &Database, provider: Provider) -> Result<Option<VerifiedAccount>, Error> {
    let mut query = db.prepare_cached("SELECT origin,email,token_type,cloud_id,identity_id,identity_label FROM settings WHERE provider=?1")?;
    let mut rows = query.query([label(provider)])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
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

fn saved(db: &Database, provider: Provider) -> Result<Option<SavedConnection>, Error> {
    let Some(account) = account(db, provider)? else {
        return Ok(None);
    };
    let token = db
        .query_row(
            "SELECT token FROM credentials WHERE provider=?1",
            [label(provider)],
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
        "SELECT EXISTS(SELECT 1 FROM credentials WHERE provider=?1)",
        [label(provider)],
        |row| row.get(0),
    )?;
    Ok(Some(ConnectionSummary {
        account,
        configured,
    }))
}

fn view(db: &Database) -> Result<Connections, Error> {
    Ok(Connections {
        revision: settings_revision(db)?,
        gitlab: summary(db, Provider::GitLab)?,
        jira: summary(db, Provider::Jira)?,
        scope: scope::read(db)?,
    })
}

fn save(db: &Database, connection: SavedConnection) -> Result<(), Error> {
    let account = connection.account;
    let token = connection.token.ok_or(Error::InvalidRequest)?;
    let provider = label(account.connection.provider());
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
    db.execute("INSERT INTO settings(provider,origin,email,token_type,cloud_id,identity_id,identity_label)
        VALUES(?1,?2,?3,?4,?5,?6,?7)
        ON CONFLICT(provider) DO UPDATE SET origin=excluded.origin,email=excluded.email,token_type=excluded.token_type,
            cloud_id=excluded.cloud_id,identity_id=excluded.identity_id,identity_label=excluded.identity_label",
        params![provider, account.connection.origin(), email, token_type, account.tenant, account.identity.id, account.identity.label])?;
    db.execute(
        "INSERT INTO credentials(provider,token) VALUES(?1,?2)
        ON CONFLICT(provider) DO UPDATE SET token=excluded.token",
        params![provider, token.expose()],
    )?;
    Ok(())
}

fn recheck(db: &Database, expected: Revision) -> Result<(), Error> {
    if settings_revision(db)? != expected {
        return Err(Error::StaleRevision);
    }
    Ok(())
}

fn pinned(db: &Database) -> Result<bool, Error> {
    Ok(
        db.query_row("SELECT EXISTS(SELECT 1 FROM retained_reviews)", [], |row| {
            row.get(0)
        })?,
    )
}

fn label(provider: Provider) -> &'static str {
    match provider {
        Provider::GitLab => "gitlab",
        Provider::Jira => "jira",
    }
}

fn advance(
    tx: &mut WriteTransaction<'_>,
    expected: Revision,
) -> Result<Snapshot<Connections>, Error> {
    let next = expected.checked_add(1).ok_or(Error::Internal)?;
    tx.execute(
        "UPDATE service_state SET settings_revision=?1 WHERE singleton=1",
        [next.as_sqlite_integer()],
    )?;
    advance_queue(tx)?;
    crate::events::record(tx, &[ResourceKey::Settings, ResourceKey::Queue])?;
    snapshot(tx, view(tx)?)
}
