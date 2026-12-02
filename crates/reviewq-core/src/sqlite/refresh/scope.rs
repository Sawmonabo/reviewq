use std::collections::HashSet;

use reviewq_protocol::events::ResourceKey;
use reviewq_store::WriteTransaction;
use rusqlite::Connection;

use crate::access::AppError;
use crate::git_hosting::MrIdentity;
use crate::sources::{MAX_PUBLICATION_REVIEWS, RefreshAttempt, SourceObservation};
use crate::sqlite::queue::{identity, save_observations};
use crate::sqlite::workspace::advance_queue;

mod stage;

pub(super) fn prepare(
    db: &mut Connection,
    source: Option<&SourceObservation>,
) -> Result<(), AppError> {
    let scratch = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    stage::initialize(&scratch)?;
    stage::clear(&scratch)?;
    if let Some(source) = source {
        if source.reviews.len() > MAX_PUBLICATION_REVIEWS
            || source.owned.len() > MAX_PUBLICATION_REVIEWS
        {
            return Err(AppError::PayloadTooLarge);
        }
        stage::load(&scratch, source)?;
    }
    scratch.commit()?;
    Ok(())
}

pub(super) use stage::clear;

/// All persistent source writes happen after staging and the observation fence.
pub(super) fn publish(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    source: SourceObservation,
) -> Result<Option<i64>, AppError> {
    let excluded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM refresh_mrs q WHERE q.discovered=1 AND NOT EXISTS (
           SELECT 1 FROM configured_projects p WHERE (p.origin,p.project_id)=(q.origin,q.project_id)))",
        [],
        |row| row.get(0),
    )?;
    if excluded {
        return Err(AppError::NotFound);
    }
    let stale: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM refresh_mrs q JOIN reviews r USING(origin,project_id,iid)
               WHERE (r.observation_cursor>?1 OR q.updated_at_ms<r.updated_at_ms) AND {CHANGED_FACTS})"
        ),
        [attempt.id.as_sqlite_integer()],
        |row| row.get(0),
    )?;
    if stale {
        return Ok(None);
    }
    let changed = changed_sources(tx)?;
    let updated = source
        .reviews
        .into_values()
        .map(|(review, _)| review)
        .chain(source.owned)
        .filter(|review| changed.contains(&review.identity))
        .collect::<Vec<_>>();
    if !updated.is_empty() {
        save_observations(tx, &updated)?;
    }
    let retained = crate::sqlite::queue::tracking::retain_current_tickets(tx, None)?;
    let discoveries = stage::discover(tx)?;
    let scope = stage::replace_scope(tx)?;
    let retained = if scope {
        crate::sqlite::queue::tracking::retain_current_tickets(tx, Some(attempt.id))? || retained
    } else {
        retained
    };
    if discoveries || scope || retained {
        if updated.is_empty() {
            advance_queue(tx)?;
        }
        crate::events::record(
            tx,
            if scope || retained {
                &[ResourceKey::Queue, ResourceKey::Ticket(None)]
            } else {
                &[ResourceKey::Queue]
            },
        )?;
    }
    let total = tx.query_row(
        "SELECT (SELECT count(*) FROM review_discoveries)
            + (SELECT count(DISTINCT i.ticket_key) FROM scoped_issues i
               WHERE NOT EXISTS (SELECT 1 FROM scoped_review_issues a WHERE a.ticket_key=i.ticket_key))",
        [],
        |row| row.get(0),
    )?;
    Ok(Some(total))
}

const CHANGED_FACTS: &str = "(q.project_path,q.title,q.head_sha,q.state,q.updated_at_ms,q.author_id,q.author_username,q.draft)
            IS DISTINCT FROM (r.project_path,r.title,r.head_sha,r.state,r.updated_at_ms,r.author_id,r.author_username,r.draft)";

fn changed_sources(db: &Connection) -> Result<HashSet<MrIdentity>, AppError> {
    let statement = format!(
        "SELECT q.origin,q.project_id,q.iid FROM refresh_mrs q
         LEFT JOIN reviews r USING(origin,project_id,iid)
         WHERE r.review_id IS NULL OR (q.updated_at_ms>=r.updated_at_ms AND {CHANGED_FACTS})"
    );
    let mut query = db.prepare_cached(&statement)?;
    let mut rows = query.query([])?;
    let mut result = HashSet::new();
    while let Some(row) = rows.next()? {
        result.insert(identity(row, 0)?);
    }
    Ok(result)
}
