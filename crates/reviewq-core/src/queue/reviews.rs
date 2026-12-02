//! The stored merge requests: saving what a source observed, finding one, and who may read it.

use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::{MAX_INVALIDATION_KEYS, ResourceKey};
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::providers::agents::identity::AgentIdentity;
use crate::providers::git_hosting::reviews::{ReviewAuthor, ReviewSource};
use crate::providers::git_hosting::{GitHostingOrigin, MrIdentity};
use crate::rows::{parse, parsed, text};

pub(crate) enum ReadScope {
    Local,
    /// The agent tools: every configured project, never a retained review of one that is not.
    Agent,
    Review(ReviewId),
}

impl ReviewSource {
    pub fn web_url(&self) -> Result<String, Error> {
        let mut url =
            url::Url::parse(self.identity.origin().as_str()).map_err(|_| Error::Internal)?;
        url.path_segments_mut()
            .map_err(|_| Error::Internal)?
            .extend(self.project_path.split('/'))
            .extend(["-", "merge_requests", &self.identity.iid().to_string()]);
        Ok(url.into())
    }
}

pub(crate) fn save_observations(
    tx: &mut WriteTransaction<'_>,
    source: &[ReviewSource],
) -> Result<Vec<ReviewId>, Error> {
    let mut results = Vec::with_capacity(source.len());
    let mut changed = Vec::new();
    let mut inbox = Vec::new();
    for item in source {
        let (id, written) = save_review(tx, item, true)?;
        if written
            && item.state != MergeRequestState::Open
            && on_review_closed(tx, &id, &mut inbox)?
        {
            changed.push(ResourceKey::Followup(Some(id.clone())));
        }
        if written {
            if let Some(id) = crate::sqlite::notifications::gitlab::observe_head(
                tx,
                &id,
                &item.head_sha,
                item.updated_at_ms,
            )? {
                inbox.push(id);
            }
            changed.push(ResourceKey::Review(Some(id.clone())));
        }
        results.push(id);
    }
    if !changed.is_empty() {
        super::advance(tx)?;
        for group in changed.chunks(MAX_INVALIDATION_KEYS - 1) {
            let mut keys = vec![ResourceKey::Queue];
            keys.extend_from_slice(group);
            crate::events::record(tx, &keys)?;
        }
    }
    crate::notifications::publish(tx, &inbox)?;
    Ok(results)
}

pub(crate) fn scope(connection: &Connection, actor: &Actor) -> Result<ReadScope, Error> {
    match actor.scope() {
        ActorScope::LocalOperator => Ok(ReadScope::Local),
        ActorScope::Agent => Ok(ReadScope::Agent),
        ActorScope::AgentSession(native) => {
            native_review(connection, native).map(ReadScope::Review)
        }
    }
}

pub(crate) fn configured(connection: &Connection, identity: &MrIdentity) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM settings_projects WHERE origin=?1 AND project_id=?2",
            params![
                identity.origin().as_str(),
                identity.project_id().as_sqlite_integer()
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn allow_review(
    connection: &Connection,
    scope: ReadScope,
    id: &ReviewId,
    source: &MrIdentity,
) -> Result<(), Error> {
    let retained = || {
        Ok::<_, Error>(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM retained_reviews WHERE review_id=?1)",
            [id.as_str()],
            |row| row.get::<_, bool>(0),
        )?)
    };
    let discovered = || {
        Ok::<_, Error>(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_discoveries WHERE review_id=?1)",
            [id.as_str()],
            |row| row.get::<_, bool>(0),
        )?)
    };
    let allowed = match scope {
        ReadScope::Local => retained()? || (configured(connection, source)? && discovered()?),
        ReadScope::Agent => configured(connection, source)? && (retained()? || discovered()?),
        ReadScope::Review(own) => &own == id,
    };
    if !allowed {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(crate) fn identity(connection: &Connection, review: &ReviewId) -> Result<MrIdentity, Error> {
    let mut statement = connection
        .prepare_cached("SELECT origin, project_id, iid FROM reviews WHERE review_id=?1")?;
    let mut rows = statement.query([review.as_str()])?;
    row_identity(rows.next()?.ok_or(Error::NotFound)?, 0)
}

pub(crate) fn source(db: &Connection, review: &ReviewId) -> Result<ReviewSource, Error> {
    let mut statement = db.prepare_cached(
        "SELECT origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms,author_id,author_username,draft
         FROM reviews WHERE review_id=?1")?;
    let mut rows = statement.query([review.as_str()])?;
    let row = rows.next()?.ok_or(Error::NotFound)?;
    Ok(ReviewSource {
        identity: row_identity(row, 0)?,
        project_path: row.get(3)?,
        title: row.get(4)?,
        head_sha: parse(text(row, 5)?)?,
        state: parsed(row, 6)?,
        updated_at_ms: row.get(7)?,
        author: read_author(row, 8)?,
        draft: row.get(10)?,
    })
}

pub(crate) fn find_review_id(
    connection: &Connection,
    source: &MrIdentity,
) -> Result<Option<ReviewId>, Error> {
    let value = connection
        .query_row(
            "SELECT review_id FROM reviews WHERE origin=?1 AND project_id=?2 AND iid=?3",
            params![
                source.origin().as_str(),
                source.project_id().as_sqlite_integer(),
                source.iid().as_sqlite_integer()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    value.map(|id| parse(&id)).transpose()
}

pub(crate) fn save_review(
    connection: &Connection,
    source: &ReviewSource,
    refresh: bool,
) -> Result<(ReviewId, bool), Error> {
    if source.project_path.is_empty()
        || source.project_path.len() > 4096
        || source.title.len() > 16 * 1024
    {
        return Err(Error::InvalidRequest);
    }
    let id = find_review_id(connection, &source.identity)?;
    let author_id = author_number(source)?;
    let author_name = source
        .author
        .as_ref()
        .map(|author| author.username.as_str());
    if let Some(review_id) = id {
        let changed = refresh
            && connection.execute(
                "UPDATE reviews SET project_path=?2, title=?3, head_sha=?4, state=?5, updated_at_ms=?6,
                 author_id=?7,author_username=?8,draft=?9,observation_cursor=(SELECT event_head+1 FROM store_meta WHERE singleton=1)
                 WHERE review_id=?1 AND updated_at_ms<=?6
                   AND (project_path,title,head_sha,state,updated_at_ms,author_id,author_username,draft)
                        IS DISTINCT FROM (?2,?3,?4,?5,?6,?7,?8,?9)",
                params![review_id.as_str(), source.project_path, source.title, source.head_sha.as_str(),
                        source.state.as_str(), source.updated_at_ms,author_id,author_name,source.draft],
            )? == 1;
        return Ok((review_id, changed));
    }
    let review_id: ReviewId = parse(&Uuid::new_v4().to_string())?;
    connection.execute(
        "INSERT INTO reviews(review_id, origin, project_id, iid, project_path, title, head_sha, state,
          updated_at_ms, author_id,author_username,draft,observation_cursor)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,?10,?11,?12,
           (SELECT event_head+1 FROM store_meta WHERE singleton=1))",
        params![review_id.as_str(), source.identity.origin().as_str(), source.identity.project_id().as_sqlite_integer(),
                source.identity.iid().as_sqlite_integer(), source.project_path, source.title, source.head_sha.as_str(),
                source.state.as_str(), source.updated_at_ms,author_id,author_name,source.draft],
    )?;
    Ok((review_id, true))
}

pub(crate) fn check_observation(
    db: &Connection,
    before: EventCursor,
    item: &ReviewSource,
) -> Result<(), Error> {
    let newer = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM reviews r WHERE origin=?1 AND project_id=?2 AND iid=?3
          AND observation_cursor>?4
          AND (project_path,title,head_sha,state,updated_at_ms,author_id,author_username,draft)
            IS DISTINCT FROM (?5,?6,?7,?8,?9,?10,?11,?12))",
        )?
        .query_row(
            params![
                item.identity.origin().as_str(),
                item.identity.project_id().as_sqlite_integer(),
                item.identity.iid().as_sqlite_integer(),
                before.as_sqlite_integer(),
                item.project_path,
                item.title,
                item.head_sha.as_str(),
                item.state.as_str(),
                item.updated_at_ms,
                author_number(item)?,
                item.author.as_ref().map(|author| author.username.as_str()),
                item.draft,
            ],
            |row| row.get::<_, bool>(0),
        )?;
    if newer {
        return Err(Error::StaleRevision);
    }
    Ok(())
}

pub(crate) fn author_number(review: &ReviewSource) -> Result<Option<i64>, Error> {
    review
        .author
        .as_ref()
        .map(|author| i64::try_from(author.id))
        .transpose()
        .map_err(|_| Error::InvalidRequest)
}

pub(crate) fn row_identity(row: &Row<'_>, offset: usize) -> Result<MrIdentity, Error> {
    let origin =
        GitHostingOrigin::from_canonical(text(row, offset)?).map_err(|_| Error::Internal)?;
    let project =
        ProjectId::try_from(row.get::<_, i64>(offset + 1)?).map_err(|_| Error::Internal)?;
    let iid =
        MergeRequestIid::try_from(row.get::<_, i64>(offset + 2)?).map_err(|_| Error::Internal)?;
    Ok(MrIdentity::new(origin, project, iid))
}

pub(super) fn read_author(row: &Row<'_>, offset: usize) -> Result<Option<ReviewAuthor>, Error> {
    let id: Option<i64> = row.get(offset)?;
    id.map(|id| {
        Ok(ReviewAuthor {
            id: u64::try_from(id).map_err(|_| Error::Internal)?,
            username: row.get(offset + 1)?,
        })
    })
    .transpose()
}

/// What ends when the merge request of `review` is no longer open, in this order: its passes,
/// the report failures that needed the reviewer (their notifications join `inbox`), and its
/// follow-up monitor. Whether the monitor changed.
fn on_review_closed(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    inbox: &mut Vec<reviewq_protocol::ids::NotificationId>,
) -> Result<bool, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    crate::sqlite::ledger::passes::end_for_review(tx, review, now)?;
    let alerts = crate::sqlite::reports::failures::unresolved_alerts(tx, review, None)?;
    inbox.extend(crate::notifications::withdraw(tx, alerts)?);
    crate::followups::archive_monitor(tx, review, now)
}

fn native_review(connection: &Connection, native: &AgentIdentity) -> Result<ReviewId, Error> {
    let review = connection
        .query_row(
            "SELECT runs.review_id FROM sessions JOIN runs USING(run_id)
         WHERE provider=?1 AND profile=?2 AND native_id=?3",
            params![
                native.provider().as_str(),
                native.profile().as_path().as_os_str().as_bytes(),
                native.native_id().as_str()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    review.parse().map_err(|_| Error::Internal)
}
