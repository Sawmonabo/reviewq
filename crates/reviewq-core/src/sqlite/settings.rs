//! Settings projection and private credential reads under the same revision fence.

use std::collections::HashSet;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use rusqlite::{Connection as Database, OptionalExtension, params};

use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::providers::connections::{
    Connection, Identity, SavedConnection, SecretToken, VerifiedAccount,
};
use crate::providers::git_hosting::reviews::ReviewAuthor;
use crate::settings::scope::{JiraTokenType, Provider};
use crate::settings::{self, ConnectionSummary, Connections, SavedCredentials, SettingsStore};

pub(crate) mod scope;

const REVIEWER_SUGGESTIONS: usize = 20;
const RECENT_REVIEWS: u32 = 256;

impl SettingsStore for Core {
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
                            revision: settings::revision(db)?,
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
                settings::recheck(db, expected)?;
                let mut statement = db.prepare_cached(
                    "SELECT r.author_id, r.author_username
                     FROM reviews r JOIN settings_projects p USING (origin, project_id)
                     JOIN connections s ON s.kind='git_hosting' AND s.origin=r.origin
                     JOIN credentials c ON c.kind=s.kind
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
}

pub(crate) fn account(db: &Database, provider: Provider) -> Result<Option<VerifiedAccount>, Error> {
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

pub(crate) fn view(db: &Database) -> Result<Connections, Error> {
    Ok(Connections {
        revision: settings::revision(db)?,
        gitlab: summary(db, Provider::GitLab)?,
        jira: summary(db, Provider::Jira)?,
        scope: scope::read(db)?,
    })
}

pub(crate) fn save(db: &Database, connection: SavedConnection) -> Result<(), Error> {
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

pub(crate) fn pinned(db: &Database) -> Result<bool, Error> {
    Ok(
        db.query_row("SELECT EXISTS(SELECT 1 FROM retained_reviews)", [], |row| {
            row.get(0)
        })?,
    )
}

pub(crate) fn label(provider: Provider) -> &'static str {
    match provider {
        Provider::GitLab => "gitlab",
        Provider::Jira => "jira",
    }
}

/// The connection kind a provider's row is saved under.
pub(crate) fn kind(provider: Provider) -> &'static str {
    match provider {
        Provider::GitLab => "git_hosting",
        Provider::Jira => "issue_tracker",
    }
}
