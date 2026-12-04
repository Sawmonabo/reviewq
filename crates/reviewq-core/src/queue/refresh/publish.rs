//! Publishing what a refresh staged in one write: the changed merge requests a chunk at a time,
//! then the scope replaced from staging with set statements. The write reads the staged rows in
//! index order and writes only what changed; it writes no staged row, and the owner's rows are
//! deleted after it.

use reviewq_protocol::events::ResourceKey;
use reviewq_store::WriteTransaction;
use rusqlite::params;

use super::RefreshAttempt;
use crate::Error;
use crate::queue::reviews::read_source;
use crate::queue::{advance, next_cursor, save_observation_chunk, tracking};

#[cfg(test)]
mod tests;

/// As many changed merge requests as one chunk of the publish reads from staging and saves.
const CHUNK: i64 = 500;

const CHANGED_FACTS: &str = "(q.project_path,q.title,q.head_sha,q.state,q.updated_at_ms,q.author_id,q.author_username,q.draft)
            IS DISTINCT FROM (r.project_path,r.title,r.head_sha,r.state,r.updated_at_ms,r.author_id,r.author_username,r.draft)";
/// A staged merge request whose stored row is newer than this read, as one a follow-up saved
/// while the refresh ran: it keeps its stored facts, links and discovery. `?2` is the attempt.
const NEWER_STORED: &str = "(r.observation_cursor>?2 OR q.updated_at_ms<r.updated_at_ms)";
/// The staged merge request `q` changes what is stored: no stored row, or one at most as new
/// with other facts.
const CHANGES_STORED: &str = "NOT EXISTS (
    SELECT 1 FROM reviews r WHERE (r.origin,r.project_id,r.iid)=(q.origin,q.project_id,q.iid)
      AND NOT (q.updated_at_ms>=r.updated_at_ms AND {CHANGED_FACTS}))";
/// The review `{review}` is one of the publish's newer ones, given as the JSON array `?2` of
/// their stored review IDs.
const NEWER_REVIEW: &str = "EXISTS (SELECT 1 FROM json_each(?2) n WHERE n.value={review})";

/// Publishes what `attempt` staged under `owner`. All persistent source writes happen here,
/// after staging and the observation fence.
pub(super) fn publish(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    owner: i64,
) -> Result<i64, Error> {
    let excluded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM staged_reviews q WHERE q.owner=?1 AND q.discovered=1
           AND NOT EXISTS (SELECT 1 FROM settings_projects p
             WHERE (p.origin,p.project_id)=(q.origin,q.project_id)))",
        [owner],
        |row| row.get(0),
    )?;
    if excluded {
        return Err(Error::NotFound);
    }
    let newer = newer(tx, attempt, owner)?;
    let updated = save_changed(tx, owner)?;
    let retained = tracking::retain_current_tickets(tx, None)?;
    let discoveries = discover(tx, owner, &newer)?;
    let scope = replace_scope(tx, owner, &newer)?;
    let retained = if scope {
        tracking::retain_current_tickets(tx, Some(attempt.id))? || retained
    } else {
        retained
    };
    if updated {
        advance(tx)?;
    }
    if discoveries || scope || retained {
        if !updated {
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
    Ok(total)
}

/// The stored review IDs of the staged merge requests whose stored row is newer than this
/// read, as a JSON array, read once before anything is saved: saving a chunk changes the stored
/// rows the rule reads. Only a row a follow-up saved while the refresh ran is one.
fn newer(tx: &WriteTransaction<'_>, attempt: RefreshAttempt, owner: i64) -> Result<String, Error> {
    Ok(tx
        .prepare_cached(&format!(
            "SELECT json_group_array(r.review_id) FROM staged_reviews q
             JOIN reviews r USING(origin,project_id,iid)
             WHERE q.owner=?1 AND {NEWER_STORED} AND {CHANGED_FACTS}"
        ))?
        .query_row(params![owner, attempt.id.as_sqlite_integer()], |row| {
            row.get(0)
        })?)
}

/// Saves the staged merge requests that change what is stored a chunk at a time, in key order,
/// each observed at the one cursor of this publish, and says whether one changed. A chunk's
/// rule reads only its own rows' stored rows, which no chunk before it saved.
fn save_changed(tx: &mut WriteTransaction<'_>, owner: i64) -> Result<bool, Error> {
    let cursor = next_cursor(tx)?;
    let mut after = (String::new(), String::new(), String::new());
    let mut changed = false;
    loop {
        let chunk = {
            let changes = CHANGES_STORED.replace("{CHANGED_FACTS}", CHANGED_FACTS);
            let mut query = tx.prepare_cached(&format!(
                "SELECT origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms,
                   author_id,author_username,draft FROM staged_reviews q
                 WHERE owner=?1 AND (origin,project_id,iid)>(?2,?3,?4) AND {changes}
                 ORDER BY origin,project_id,iid LIMIT ?5"
            ))?;
            let mut rows = query.query(params![owner, after.0, after.1, after.2, CHUNK])?;
            let mut chunk = Vec::new();
            while let Some(row) = rows.next()? {
                chunk.push(read_source(row)?);
            }
            chunk
        };
        let Some(last) = chunk.last() else {
            return Ok(changed);
        };
        after = (
            last.identity.origin().as_str().to_owned(),
            last.identity.project_id().as_str().to_owned(),
            last.identity.iid().as_str().to_owned(),
        );
        changed |= save_observation_chunk(tx, &chunk, cursor)?;
    }
}

/// Keeps a discovery for each staged merge request discovered, and for each newer one, and
/// says whether one came or went.
fn discover(tx: &WriteTransaction<'_>, owner: i64, newer: &str) -> Result<bool, Error> {
    let newer_review = NEWER_REVIEW.replace("{review}", "d.review_id");
    let removed = tx
        .prepare_cached(&format!(
            "DELETE FROM review_discoveries AS d
             WHERE NOT {newer_review} AND NOT EXISTS (
               SELECT 1 FROM reviews r JOIN staged_reviews q USING(origin,project_id,iid)
               WHERE r.review_id=d.review_id AND q.owner=?1 AND q.discovered=1)"
        ))?
        .execute(params![owner, newer])?;
    let newer_review = NEWER_REVIEW.replace("{review}", "r.review_id");
    let added = tx
        .prepare_cached(&format!(
            "INSERT INTO review_discoveries(review_id)
             SELECT r.review_id FROM staged_reviews q JOIN reviews r USING(origin,project_id,iid)
             WHERE q.owner=?1 AND q.discovered=1 AND NOT {newer_review}
             ON CONFLICT DO NOTHING"
        ))?
        .execute(params![owner, newer])?;
    Ok(removed != 0 || added != 0)
}

/// Replaces the scope with what `owner` staged, and says whether it changed. A newer merge
/// request keeps the links it has now, and so does a ticket whose closed matches wait on a
/// project's unread history: the next refresh brings them up to date.
fn replace_scope(tx: &WriteTransaction<'_>, owner: i64, newer: &str) -> Result<bool, Error> {
    let newer_link = NEWER_REVIEW.replace("{review}", "p.review_id");
    let newer_staged = NEWER_REVIEW.replace("{review}", "r.review_id");
    let statements = [
        "DELETE FROM scoped_sprints AS p WHERE NOT EXISTS (
           SELECT 1 FROM staged_sprints s WHERE (s.owner,s.board_id,s.sprint_id)=(?1,p.board_id,p.sprint_id))",
        "INSERT INTO scoped_sprints(board_id,sprint_id,label,active)
         SELECT board_id,sprint_id,label,active FROM staged_sprints WHERE owner=?1
         ON CONFLICT(board_id,sprint_id) DO UPDATE SET label=excluded.label,active=excluded.active
         WHERE (label,active) IS DISTINCT FROM (excluded.label,excluded.active)",
        "DELETE FROM scoped_issues AS p WHERE NOT EXISTS (
           SELECT 1 FROM staged_issues s WHERE (s.owner,s.board_id,s.ticket_key)=(?1,p.board_id,p.ticket_key))",
        "INSERT INTO scoped_issues(board_id,ticket_key,title,project_key,status_id,status,assignee,
           priority,estimate,estimate_warning)
         SELECT board_id,ticket_key,title,project_key,status_id,status,assignee,priority,estimate,
           estimate_warning FROM staged_issues WHERE owner=?1
         ON CONFLICT(board_id,ticket_key) DO UPDATE SET
           title=excluded.title,project_key=excluded.project_key,status_id=excluded.status_id,
           status=excluded.status,assignee=excluded.assignee,priority=excluded.priority,
           estimate=excluded.estimate,estimate_warning=excluded.estimate_warning
         WHERE (title,project_key,status_id,status,assignee,priority,estimate,estimate_warning)
              IS DISTINCT FROM (excluded.title,excluded.project_key,excluded.status_id,
                                excluded.status,excluded.assignee,excluded.priority,
                                excluded.estimate,excluded.estimate_warning)",
        "DELETE FROM scoped_issue_sprints AS p WHERE NOT EXISTS (
           SELECT 1 FROM staged_issue_sprints s
           WHERE (s.owner,s.board_id,s.ticket_key,s.sprint_id)=(?1,p.board_id,p.ticket_key,p.sprint_id))",
        "INSERT INTO scoped_issue_sprints(board_id,ticket_key,sprint_id)
         SELECT board_id,ticket_key,sprint_id FROM staged_issue_sprints WHERE owner=?1
         ON CONFLICT DO NOTHING",
        "DELETE FROM loaded_sprints AS p WHERE EXISTS (
           SELECT 1 FROM staged_loaded_sprints q WHERE q.owner=?1 AND q.retired=1
           AND (q.board_id,q.sprint_id)=(p.board_id,p.sprint_id))",
        "DELETE FROM loaded_sprint_issues AS p WHERE EXISTS (
           SELECT 1 FROM staged_loaded_sprints q WHERE (q.owner,q.board_id,q.sprint_id)=(?1,p.board_id,p.sprint_id))
           AND NOT EXISTS (SELECT 1 FROM staged_sprint_tickets q
                 WHERE (q.owner,q.board_id,q.sprint_id,q.ticket_key)=(?1,p.board_id,p.sprint_id,p.ticket_key))",
        "INSERT INTO loaded_sprint_issues(board_id,sprint_id,ticket_key)
         SELECT q.board_id,q.sprint_id,q.ticket_key FROM staged_sprint_tickets q
         JOIN loaded_sprints s USING(board_id,sprint_id)
         WHERE q.owner=?1 ON CONFLICT DO NOTHING",
    ];
    let mut changed = false;
    for statement in statements {
        changed |= tx.prepare_cached(statement)?.execute([owner])? != 0;
    }
    // The links go after the tickets they name.
    changed |= tx
        .prepare_cached(&format!(
            "DELETE FROM scoped_review_issues AS p WHERE NOT {newer_link}
               AND NOT EXISTS (SELECT 1 FROM staged_waiting w
                 WHERE (w.owner,w.board_id,w.ticket_key)=(?1,p.board_id,p.ticket_key))
               AND NOT EXISTS (SELECT 1 FROM reviews r JOIN staged_links s
                 ON (s.owner,s.origin,s.project_id,s.iid)=(?1,r.origin,r.project_id,r.iid)
                 WHERE r.review_id=p.review_id AND (s.board_id,s.ticket_key)=(p.board_id,p.ticket_key))"
        ))?
        .execute(params![owner, newer])?
        != 0;
    changed |= tx
        .prepare_cached(&format!(
            "INSERT INTO scoped_review_issues(review_id,board_id,ticket_key)
             SELECT r.review_id,s.board_id,s.ticket_key FROM staged_links s
             JOIN reviews r USING(origin,project_id,iid)
             WHERE s.owner=?1 AND NOT {newer_staged} ON CONFLICT DO NOTHING"
        ))?
        .execute(params![owner, newer])?
        != 0;
    Ok(changed)
}
