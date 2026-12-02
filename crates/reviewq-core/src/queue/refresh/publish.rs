//! Staging a finished scan in the connection's TEMP tables, and publishing it in one write.

use std::collections::HashSet;

use reviewq_protocol::events::ResourceKey;
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, params};

use super::{MAX_PUBLICATION_REVIEWS, RefreshAttempt, SourceObservation};
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue::reviews::{author_number, row_identity, save_observations};
use crate::queue::{advance, tracking};

const CHANGED_FACTS: &str = "(q.project_path,q.title,q.head_sha,q.state,q.updated_at_ms,q.author_id,q.author_username,q.draft)
            IS DISTINCT FROM (r.project_path,r.title,r.head_sha,r.state,r.updated_at_ms,r.author_id,r.author_username,r.draft)";

pub(super) fn prepare(
    db: &mut Connection,
    source: Option<&SourceObservation>,
) -> Result<(), Error> {
    let scratch = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    initialize(&scratch)?;
    clear(&scratch)?;
    if let Some(source) = source {
        if source.reviews.len() > MAX_PUBLICATION_REVIEWS
            || source.owned.len() > MAX_PUBLICATION_REVIEWS
        {
            return Err(Error::PayloadTooLarge);
        }
        load(&scratch, source)?;
    }
    scratch.commit()?;
    Ok(())
}

/// All persistent source writes happen after staging and the observation fence.
pub(super) fn publish(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    source: SourceObservation,
) -> Result<Option<i64>, Error> {
    let excluded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM refresh_mrs q WHERE q.discovered=1 AND NOT EXISTS (
           SELECT 1 FROM settings_projects p WHERE (p.origin,p.project_id)=(q.origin,q.project_id)))",
        [],
        |row| row.get(0),
    )?;
    if excluded {
        return Err(Error::NotFound);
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
    let retained = tracking::retain_current_tickets(tx, None)?;
    let discoveries = discover(tx)?;
    let scope = replace_scope(tx)?;
    let retained = if scope {
        tracking::retain_current_tickets(tx, Some(attempt.id))? || retained
    } else {
        retained
    };
    if discoveries || scope || retained {
        if updated.is_empty() {
            advance(tx)?;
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

pub(super) fn clear(db: &Connection) -> Result<(), Error> {
    db.execute_batch(
        "DELETE FROM refresh_mrs; DELETE FROM refresh_sprints; DELETE FROM refresh_issues;
         DELETE FROM refresh_membership; DELETE FROM refresh_links; DELETE FROM refresh_review_issues;
         DELETE FROM refresh_loaded_sprints; DELETE FROM refresh_loaded_sprint_issues;",
    )?;
    Ok(())
}

fn changed_sources(db: &Connection) -> Result<HashSet<MrIdentity>, Error> {
    let statement = format!(
        "SELECT q.origin,q.project_id,q.iid FROM refresh_mrs q
         LEFT JOIN reviews r USING(origin,project_id,iid)
         WHERE r.review_id IS NULL OR (q.updated_at_ms>=r.updated_at_ms AND {CHANGED_FACTS})"
    );
    let mut query = db.prepare_cached(&statement)?;
    let mut rows = query.query([])?;
    let mut result = HashSet::new();
    while let Some(row) = rows.next()? {
        result.insert(row_identity(row, 0)?);
    }
    Ok(result)
}

fn initialize(db: &Connection) -> Result<(), Error> {
    db.execute_batch(include_str!("staging.sql"))?;
    Ok(())
}

fn load(db: &Connection, source: &SourceObservation) -> Result<(), Error> {
    let mut mrs = db
        .prepare_cached("INSERT INTO refresh_mrs VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)")?;
    let mut attach = db.prepare_cached("INSERT INTO refresh_links VALUES(?1,?2,?3,?4,?5)")?;
    let mut save_review = |row: &ReviewSource, discovered: bool| -> Result<(), Error> {
        mrs.execute(params![
            row.identity.origin().as_str(),
            row.identity.project_id().as_sqlite_integer(),
            row.identity.iid().as_sqlite_integer(),
            row.project_path,
            row.title,
            row.head_sha.as_str(),
            row.state.as_str(),
            row.updated_at_ms,
            author_number(row)?,
            row.author.as_ref().map(|author| author.username.as_str()),
            row.draft,
            discovered,
        ])?;
        Ok(())
    };
    for (row, links) in source.reviews.values() {
        save_review(row, true)?;
        for link in links {
            attach.execute(params![
                row.identity.origin().as_str(),
                row.identity.project_id().as_sqlite_integer(),
                row.identity.iid().as_sqlite_integer(),
                number(link.board)?,
                link.key.as_str(),
            ])?;
        }
    }
    for row in &source.owned {
        save_review(row, false)?;
    }
    let mut sprint = db.prepare_cached("INSERT INTO refresh_sprints VALUES(?1,?2,?3,?4)")?;
    for row in &source.sprints {
        sprint.execute(params![
            number(row.board)?,
            number(row.id)?,
            row.label,
            row.active
        ])?;
    }
    let mut issue =
        db.prepare_cached("INSERT INTO refresh_issues VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)")?;
    let mut membership = db.prepare_cached("INSERT INTO refresh_membership VALUES(?1,?2,?3)")?;
    for row in &source.issues {
        let board = number(row.board)?;
        let ticket = &row.ticket;
        issue.execute(params![
            board,
            ticket.key.as_str(),
            ticket.title,
            ticket.project,
            number(ticket.status_id)?,
            ticket.status,
            ticket.assignee,
            ticket.priority,
            ticket.estimate,
            ticket.estimate_warning,
        ])?;
        for &id in &row.sprint_ids {
            membership.execute(params![board, ticket.key.as_str(), number(id)?])?;
        }
    }
    let mut sprint = db.prepare_cached("INSERT INTO refresh_loaded_sprints VALUES(?1,?2,?3)")?;
    let mut member =
        db.prepare_cached("INSERT INTO refresh_loaded_sprint_issues VALUES(?1,?2,?3)")?;
    for row in &source.loaded_sprints {
        let (board, id) = (number(row.sprint.board)?, number(row.sprint.id)?);
        sprint.execute(params![board, id, false])?;
        for key in &row.tickets {
            member.execute(params![board, id, key.as_str()])?;
        }
    }
    for &(board, id) in &source.retired_sprints {
        sprint.execute(params![number(board)?, number(id)?, true])?;
    }
    Ok(())
}

fn discover(db: &Connection) -> Result<bool, Error> {
    let removed = db.execute(
        "DELETE FROM review_discoveries AS d
         WHERE NOT EXISTS (SELECT 1 FROM reviews r JOIN refresh_mrs q USING(origin,project_id,iid)
                           WHERE r.review_id=d.review_id AND q.discovered=1)",
        [],
    )?;
    let added = db.execute(
        "INSERT INTO review_discoveries(review_id)
         SELECT r.review_id FROM refresh_mrs q JOIN reviews r USING(origin,project_id,iid)
         WHERE q.discovered=1
         ON CONFLICT DO NOTHING",
        [],
    )?;
    Ok(removed != 0 || added != 0)
}

fn replace_scope(db: &Connection) -> Result<bool, Error> {
    db.execute(
        "INSERT INTO refresh_review_issues
         SELECT r.review_id,s.board_id,s.ticket_key FROM refresh_links s JOIN reviews r USING(origin,project_id,iid)",
        [],
    )?;
    let statements = [
        "DELETE FROM scoped_sprints AS p WHERE NOT EXISTS (
           SELECT 1 FROM refresh_sprints s WHERE (s.board_id,s.sprint_id)=(p.board_id,p.sprint_id))",
        "INSERT INTO scoped_sprints SELECT * FROM refresh_sprints WHERE true
         ON CONFLICT(board_id,sprint_id) DO UPDATE SET label=excluded.label,active=excluded.active
         WHERE (label,active) IS DISTINCT FROM (excluded.label,excluded.active)",
        "DELETE FROM scoped_issues AS p WHERE NOT EXISTS (
           SELECT 1 FROM refresh_issues s WHERE (s.board_id,s.ticket_key)=(p.board_id,p.ticket_key))",
        "INSERT INTO scoped_issues SELECT * FROM refresh_issues WHERE true
         ON CONFLICT(board_id,ticket_key) DO UPDATE SET
           title=excluded.title,project_key=excluded.project_key,status_id=excluded.status_id,
           status=excluded.status,assignee=excluded.assignee,priority=excluded.priority,
           estimate=excluded.estimate,estimate_warning=excluded.estimate_warning
         WHERE (title,project_key,status_id,status,assignee,priority,estimate,estimate_warning)
              IS DISTINCT FROM (excluded.title,excluded.project_key,excluded.status_id,
                                excluded.status,excluded.assignee,excluded.priority,
                                excluded.estimate,excluded.estimate_warning)",
        "DELETE FROM scoped_issue_sprints AS p WHERE NOT EXISTS (
           SELECT 1 FROM refresh_membership s
           WHERE (s.board_id,s.ticket_key,s.sprint_id)=(p.board_id,p.ticket_key,p.sprint_id))",
        "INSERT INTO scoped_issue_sprints SELECT * FROM refresh_membership WHERE true ON CONFLICT DO NOTHING",
        "DELETE FROM scoped_review_issues AS p WHERE NOT EXISTS (
           SELECT 1 FROM refresh_review_issues s
           WHERE (s.review_id,s.board_id,s.ticket_key)=(p.review_id,p.board_id,p.ticket_key))",
        "INSERT INTO scoped_review_issues SELECT * FROM refresh_review_issues WHERE true ON CONFLICT DO NOTHING",
        "DELETE FROM loaded_sprints AS p WHERE EXISTS (
           SELECT 1 FROM refresh_loaded_sprints q WHERE q.retired=1
           AND (q.board_id,q.sprint_id)=(p.board_id,p.sprint_id))",
        "DELETE FROM loaded_sprint_issues AS p WHERE EXISTS (
           SELECT 1 FROM refresh_loaded_sprints q WHERE (q.board_id,q.sprint_id)=(p.board_id,p.sprint_id))
           AND NOT EXISTS (SELECT 1 FROM refresh_loaded_sprint_issues q
                 WHERE (q.board_id,q.sprint_id,q.ticket_key)=(p.board_id,p.sprint_id,p.ticket_key))",
        "INSERT INTO loaded_sprint_issues
         SELECT q.* FROM refresh_loaded_sprint_issues q JOIN loaded_sprints s USING(board_id,sprint_id)
         WHERE true ON CONFLICT DO NOTHING",
    ];
    let mut changed = false;
    for statement in statements {
        changed |= db.prepare_cached(statement)?.execute([])? != 0;
    }
    Ok(changed)
}

fn number(id: u64) -> Result<i64, Error> {
    i64::try_from(id).map_err(|_| Error::Internal)
}
