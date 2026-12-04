//! The stored merge requests: saving what a source observed, finding one, and who may read it.

use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::{MAX_INVALIDATION_KEYS, ResourceKey};
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::providers::git_hosting::links::LinkTarget;
use crate::providers::git_hosting::reviews::{ReviewAuthor, ReviewSource};
use crate::providers::git_hosting::{GitHostingOrigin, MrIdentity};
use crate::providers::link_base;
use crate::rows::{parse, parsed, parsed_optional, text};
use crate::sessions::ReadScope;
use crate::settings::git_hosting;
use crate::{Core, Error};

impl ReviewSource {
    /// The merge request's web link, as the Git hosting provider builds it.
    pub fn web_url(&self, core: &Core) -> Result<String, Error> {
        let origin = link_base(self.identity.origin().as_str())?;
        let target = LinkTarget::MergeRequest {
            path: &self.project_path,
            iid: self.identity.iid(),
        };
        Ok(git_hosting(core)?.link(&origin, target).into())
    }
}

pub(crate) fn save_observations(
    tx: &mut WriteTransaction<'_>,
    source: &[ReviewSource],
) -> Result<Vec<ReviewId>, Error> {
    // The loop records no event, so the head stays put: every step it reaches works through
    // the connection alone.
    let cursor = next_cursor(tx)?;
    let (results, changed) = observe(tx, source, cursor)?;
    if changed {
        super::advance(tx)?;
    }
    Ok(results)
}

/// Saves one chunk of a larger publish as [`save_observations`] saves its reviews, observed at
/// `cursor`, which the publish reads once for every chunk, and says whether a review changed.
/// The publish moves the queue's revision on once itself.
pub(crate) fn save_observation_chunk(
    tx: &mut WriteTransaction<'_>,
    source: &[ReviewSource],
    cursor: i64,
) -> Result<bool, Error> {
    observe(tx, source, cursor).map(|(_, changed)| changed)
}

/// Saves each review of `source` observed at `cursor`, records an event for those that
/// changed, and answers their IDs and whether one changed.
fn observe(
    tx: &mut WriteTransaction<'_>,
    source: &[ReviewSource],
    cursor: i64,
) -> Result<(Vec<ReviewId>, bool), Error> {
    let mut results = Vec::with_capacity(source.len());
    let mut changed = Vec::new();
    let mut inbox = Vec::new();
    for item in source {
        let (id, written) = save_review(tx, item, true, cursor)?;
        if written
            && item.state != MergeRequestState::Open
            && on_review_closed(tx, &id, &mut inbox)?
        {
            changed.push(ResourceKey::Followup(Some(id.clone())));
        }
        if written {
            if let Some(id) =
                crate::notifications::observe_head(tx, &id, &item.head_sha, item.updated_at_ms)?
            {
                inbox.push(id);
            }
            changed.push(ResourceKey::Review(Some(id.clone())));
        }
        results.push(id);
    }
    for group in changed.chunks(MAX_INVALIDATION_KEYS - 1) {
        let mut keys = vec![ResourceKey::Queue];
        keys.extend_from_slice(group);
        crate::events::record(tx, &keys)?;
    }
    crate::notifications::publish(tx, &inbox)?;
    Ok((results, !changed.is_empty()))
}

pub(crate) fn configured(connection: &Connection, identity: &MrIdentity) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM settings_projects WHERE origin=?1 AND project_id=?2",
            params![identity.origin().as_str(), identity.project_id().as_str()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Refuses with `NotFound` a review that `scope` does not reach. The local operator reaches a
/// retained review, or one found in a configured project; an agent reaches a retained or found
/// review in a configured project; an agent session reaches only its own review.
pub(crate) fn allowed(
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
    read_source(rows.next()?.ok_or(Error::NotFound)?)
}

/// The review a row holds in the columns `origin,project_id,iid,project_path,title,head_sha,
/// state,updated_at_ms,author_id,author_username,draft`, in that order.
pub(super) fn read_source(row: &Row<'_>) -> Result<ReviewSource, Error> {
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
                source.project_id().as_str(),
                source.iid().as_str()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    value.map(|id| parse(&id)).transpose()
}

/// The cursor of the journal's next event, which a review or ticket saved in this transaction
/// records as where it was observed. Nothing between the saves of one caller's loop records an
/// event, so the caller reads it once.
pub(crate) fn next_cursor(db: &Connection) -> Result<i64, Error> {
    reviewq_store::events::head(db)?
        .checked_add(1)
        .and_then(|cursor| i64::try_from(cursor).ok())
        .ok_or(Error::Internal)
}

/// Saves `source` as a review, observed at `cursor`, and says whether it changed: a refresh
/// changes a stored review only with newer facts.
pub(crate) fn save_review(
    connection: &Connection,
    source: &ReviewSource,
    refresh: bool,
    cursor: i64,
) -> Result<(ReviewId, bool), Error> {
    if source.project_path.is_empty() || source.title.len() > 16 * 1024 {
        return Err(Error::InvalidRequest);
    }
    let id = find_review_id(connection, &source.identity)?;
    let author_id = author_id(source);
    let author_name = source
        .author
        .as_ref()
        .map(|author| author.username.as_str());
    if let Some(review_id) = id {
        let changed = refresh
            && connection.execute(
                "UPDATE reviews SET project_path=?2, title=?3, head_sha=?4, state=?5, updated_at_ms=?6,
                 author_id=?7,author_username=?8,draft=?9,observation_cursor=?10
                 WHERE review_id=?1 AND updated_at_ms<=?6
                   AND (project_path,title,head_sha,state,updated_at_ms,author_id,author_username,draft)
                        IS DISTINCT FROM (?2,?3,?4,?5,?6,?7,?8,?9)",
                params![review_id.as_str(), source.project_path, source.title, source.head_sha.as_str(),
                        source.state.as_str(), source.updated_at_ms,author_id,author_name,source.draft,cursor],
            )? == 1;
        return Ok((review_id, changed));
    }
    let review_id: ReviewId = parse(&Uuid::new_v4().to_string())?;
    connection.execute(
        "INSERT INTO reviews(review_id, origin, project_id, iid, project_path, title, head_sha, state,
          updated_at_ms, author_id,author_username,draft,observation_cursor)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,?10,?11,?12,?13)",
        params![review_id.as_str(), source.identity.origin().as_str(), source.identity.project_id().as_str(),
                source.identity.iid().as_str(), source.project_path, source.title, source.head_sha.as_str(),
                source.state.as_str(), source.updated_at_ms,author_id,author_name,source.draft,cursor],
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
                item.identity.project_id().as_str(),
                item.identity.iid().as_str(),
                before.as_sqlite_integer(),
                item.project_path,
                item.title,
                item.head_sha.as_str(),
                item.state.as_str(),
                item.updated_at_ms,
                author_id(item),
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

pub(crate) fn author_id(review: &ReviewSource) -> Option<&str> {
    review.author.as_ref().map(|author| author.id.as_str())
}

pub(crate) fn row_identity(row: &Row<'_>, offset: usize) -> Result<MrIdentity, Error> {
    let origin =
        GitHostingOrigin::from_canonical(text(row, offset)?).map_err(|_| Error::Internal)?;
    let project: ProjectId = parsed(row, offset + 1)?;
    let iid: MergeRequestIid = parsed(row, offset + 2)?;
    Ok(MrIdentity::new(origin, project, iid))
}

pub(super) fn read_author(row: &Row<'_>, offset: usize) -> Result<Option<ReviewAuthor>, Error> {
    parsed_optional(row, offset)?
        .map(|id| {
            Ok(ReviewAuthor {
                id,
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
    crate::reports::passes::close_for_archive(tx, review)?;
    let alerts = crate::reports::unresolved_alerts(tx, review, None)?;
    inbox.extend(crate::notifications::withdraw(tx, alerts)?);
    crate::followups::archive_monitor(tx, review, now)
}
