use reviewq_app::access::{AppError, AppFuture};
use reviewq_app::sources::{
    HistoryCandidate, HistoryPage, HistoryStart, MAX_PUBLICATION_REVIEWS, ProjectHistoryRow,
    ProjectHistoryStore,
};
use reviewq_app::workspace::ConfiguredProject;
use reviewq_domain::identity::{MergeRequestIid, Revision, TicketKey};
use rusqlite::{Connection, OptionalExtension, params};

use crate::queue::{parse, text};
use crate::workspace::settings_revision;
use crate::{SqliteStore, StoreError};

const MAX_PAGE_SIZE: usize = 100;

impl ProjectHistoryStore for SqliteStore {
    fn project_history_start(&self, project: ConfiguredProject) -> AppFuture<'_, HistoryStart> {
        Box::pin(async move {
            self.read(move |db| {
                Ok(HistoryStart {
                    settings: settings_revision(db)?,
                    watermark: watermark(db, &project)?,
                })
            })
            .await
            .map_err(StoreError::app)
        })
    }

    fn save_project_history(
        &self,
        project: ConfiguredProject,
        page: HistoryPage,
    ) -> AppFuture<'_, ()> {
        Box::pin(async move {
            if page.rows.len() > MAX_PAGE_SIZE {
                return Err(AppError::PayloadTooLarge);
            }
            // Most pages re-read only the overlap with what is stored, so a read decides first
            // and the write lock is taken only for a page that changes something.
            let read = project.clone();
            let (changed, page) = self
                .read(move |db| Ok((changes(db, &read, &page)?, page)))
                .await
                .map_err(StoreError::app)?;
            if !changed {
                return Ok(());
            }
            self.write(move |tx| {
                // Decided again: another scan may have saved the same changes since the read.
                if !changes(&tx.sql, &project, &page)? {
                    return Ok(());
                }
                let prior = advance(&tx.sql, &project, page.watermark)?;
                for row in &page.rows {
                    if !unchanged(&tx.sql, &project, row, prior)? {
                        apply(&tx.sql, &project, row)?;
                    }
                }
                Ok(())
            })
            .await
            .map_err(StoreError::app)
        })
    }

    fn project_history_candidates(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> AppFuture<'_, Option<Vec<HistoryCandidate>>> {
        Box::pin(async move {
            if keys.len() > 8192 {
                return Err(AppError::PayloadTooLarge);
            }
            self.read(move |db| {
                if watermark(db, &project)?.is_none() {
                    return Ok(None);
                }
                candidates(db, project, keys).map(Some)
            })
            .await
            .map_err(StoreError::app)
        })
    }
}

/// Refuses `page` as [`ProjectHistoryStore::save_project_history`] says, and otherwise says
/// whether saving it changes the stored history: whether there is none yet, the page moves the
/// watermark forward, or one of its rows is not [`unchanged`].
fn changes(
    db: &Connection,
    project: &ConfiguredProject,
    page: &HistoryPage,
) -> Result<bool, StoreError> {
    check(db, page.settings, project)?;
    let known = watermark(db, project)?;
    // A page read from a time extends the stored history only while that history reaches the
    // time: one cleared since needs a scan from the start, or the merge requests changed in
    // between would be missing from it.
    if let Some(from) = page.from
        && known.is_none_or(|known| known < from)
    {
        return Err(AppError::Conflict.into());
    }
    let Some(known) = known else {
        return Ok(true);
    };
    if page.watermark > known {
        return Ok(true);
    }
    for row in &page.rows {
        if !unchanged(db, project, row, Some(known))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the stored history already says what `row` says, given the `watermark` it had
/// before this page: a newer update of the same merge request, the same closed one updated at
/// the same moment, or none of it where the row would add none. The history holds closed and
/// merged merge requests only, so an open row adds nothing and removes an older stored one.
///
/// A closed row from before the watermark that the history does not hold was superseded. A
/// scan moves the watermark past a time only once it has read the list there and its first
/// read came more than the scan's minute of overlap after that time, when every update stamped
/// then shows. So that scan saw this merge request as updated then or later and saved that
/// state, and the history no longer holding the row means a newer read found it open. Saving
/// the row would bring back a closed state that newer read removed. A row at the watermark
/// itself may be one that no read has counted yet, so it is saved.
fn unchanged(
    db: &Connection,
    project: &ConfiguredProject,
    row: &ProjectHistoryRow,
    watermark: Option<i64>,
) -> Result<bool, StoreError> {
    let stored = db
        .prepare_cached(
            "SELECT title,branch,updated_at_ms FROM source_history_rows
             WHERE (origin,project_id,iid)=(?1,?2,?3)",
        )?
        .query_row(
            params![
                project.origin.as_str(),
                project.project_id.as_sqlite_integer(),
                row.iid.as_sqlite_integer()
            ],
            |stored| {
                Ok((
                    stored.get::<_, String>(0)?,
                    stored.get::<_, String>(1)?,
                    stored.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(match stored {
        None => !row.closed || watermark.is_some_and(|watermark| row.updated_at_ms < watermark),
        Some((title, branch, updated_at_ms)) => {
            updated_at_ms > row.updated_at_ms
                || (row.closed
                    && updated_at_ms == row.updated_at_ms
                    && title == row.title
                    && branch == row.branch)
        }
    })
}

/// Moves the watermark of `project` forward to `next`, and answers the one it had before, or
/// `None` when its history was not valid: that history is then replaced whole.
fn advance(
    db: &Connection,
    project: &ConfiguredProject,
    next: i64,
) -> Result<Option<i64>, StoreError> {
    let prior = watermark(db, project)?;
    let args = params![
        project.origin.as_str(),
        project.project_id.as_sqlite_integer()
    ];
    if prior.is_none() {
        db.execute(
            "DELETE FROM source_history_projects WHERE (origin,project_id)=(?1,?2)",
            args,
        )?;
    }
    db.execute(
        "INSERT INTO source_history_projects VALUES(?1,?2,?3,1)
         ON CONFLICT(origin,project_id) DO UPDATE SET watermark_ms=excluded.watermark_ms
         WHERE watermark_ms<excluded.watermark_ms",
        params![
            project.origin.as_str(),
            project.project_id.as_sqlite_integer(),
            next
        ],
    )?;
    Ok(prior)
}

/// Stores `row` in place of what the history held of its merge request: an open one leaves it
/// out.
fn apply(
    db: &Connection,
    project: &ConfiguredProject,
    row: &ProjectHistoryRow,
) -> Result<(), StoreError> {
    let args = params![
        project.origin.as_str(),
        project.project_id.as_sqlite_integer(),
        row.iid.as_sqlite_integer()
    ];
    db.prepare_cached("DELETE FROM source_history_rows WHERE (origin,project_id,iid)=(?1,?2,?3)")?
        .execute(args)?;
    if !row.closed {
        return Ok(());
    }
    db.prepare_cached("INSERT INTO source_history_rows VALUES (?1,?2,?3,?4,?5,?6)")?
        .execute(params![
            project.origin.as_str(),
            project.project_id.as_sqlite_integer(),
            row.iid.as_sqlite_integer(),
            row.title,
            row.branch,
            row.updated_at_ms
        ])?;
    let mut key = db.prepare_cached(
        "INSERT INTO source_history_keys VALUES (?1,?2,?3,?4) ON CONFLICT DO NOTHING",
    )?;
    for ticket in &row.keys {
        key.execute(params![
            project.origin.as_str(),
            project.project_id.as_sqlite_integer(),
            row.iid.as_sqlite_integer(),
            ticket.as_str()
        ])?;
    }
    Ok(())
}

fn candidates(
    db: &Connection,
    project: ConfiguredProject,
    keys: Vec<TicketKey>,
) -> Result<Vec<HistoryCandidate>, StoreError> {
    let wanted = serde_json::to_string(&keys.iter().map(TicketKey::as_str).collect::<Vec<_>>())
        .map_err(|_| AppError::Internal)?;
    let mut query = db.prepare_cached(
        "SELECT m.iid,json_group_array(m.ticket_key),r.updated_at_ms
         FROM json_each(?3) q JOIN source_history_keys m ON m.ticket_key=q.value
         JOIN source_history_rows r USING(origin,project_id,iid)
         WHERE (m.origin,m.project_id)=(?1,?2)
         GROUP BY m.iid ORDER BY m.iid LIMIT ?4",
    )?;
    let mut rows = query.query(params![
        project.origin.as_str(),
        project.project_id.as_sqlite_integer(),
        wanted,
        MAX_PUBLICATION_REVIEWS as i64 + 1
    ])?;
    let mut matching = Vec::new();
    while let Some(row) = rows.next()? {
        if matching.len() == MAX_PUBLICATION_REVIEWS {
            return Err(AppError::PayloadTooLarge.into());
        }
        let keys: Vec<String> =
            serde_json::from_str(text(row, 1)?).map_err(|_| AppError::Internal)?;
        matching.push(HistoryCandidate {
            iid: MergeRequestIid::try_from(row.get::<_, i64>(0)?)
                .map_err(|_| AppError::Internal)?,
            keys: keys
                .iter()
                .map(|key| parse(key))
                .collect::<Result<Vec<_>, _>>()?,
            updated_at_ms: row.get(2)?,
        });
    }
    Ok(matching)
}

fn watermark(db: &Connection, project: &ConfiguredProject) -> Result<Option<i64>, StoreError> {
    Ok(db
        .query_row(
            "SELECT watermark_ms FROM source_history_projects
         WHERE (origin,project_id,valid)=(?1,?2,1)",
            params![
                project.origin.as_str(),
                project.project_id.as_sqlite_integer(),
            ],
            |row| row.get(0),
        )
        .optional()?)
}

/// Refuses a page read under other settings, or for a project no longer configured.
fn check(
    db: &Connection,
    settings: Revision,
    project: &ConfiguredProject,
) -> Result<(), StoreError> {
    let configured = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM configured_projects WHERE (origin,project_id)=(?1,?2))",
        params![
            project.origin.as_str(),
            project.project_id.as_sqlite_integer()
        ],
        |row| row.get::<_, bool>(0),
    )?;
    if !configured || settings_revision(db)? != settings {
        return Err(AppError::StaleRevision.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
