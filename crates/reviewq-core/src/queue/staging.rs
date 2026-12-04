//! The owners of staged rows: a queue refresh, a sprint load or an archive sprint filter. What
//! each reads is written to the database page by page under its owner, and deleting the owner
//! deletes it.

use reviewq_protocol::ids::provider::SprintId;
use rusqlite::{Connection, params};

use crate::providers::issue_trackers::provider::{BoardScope, IssueTrackerConnection};
use crate::{Core, Error};

/// What staged rows are read for.
#[derive(Clone, Copy)]
pub(super) enum StagingKind {
    Refresh,
    SprintLoad,
    ArchiveFilter,
}

impl StagingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::SprintLoad => "sprint_load",
            Self::ArchiveFilter => "archive_filter",
        }
    }
}

/// A new owner of `kind` that rows are staged under.
pub(super) async fn open(core: &Core, kind: StagingKind) -> Result<i64, Error> {
    core.store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO staging_owners(kind) VALUES(?1)",
                [kind.as_str()],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .await
}

/// Deletes `owner` and every row staged under it, in its own write.
pub(super) async fn discard(core: &Core, owner: i64) -> Result<(), Error> {
    core.store().write(move |tx| close(tx, owner)).await
}

/// Deletes `owner` and every row staged under it, inside the caller's transaction.
pub(super) fn close(db: &Connection, owner: i64) -> Result<(), Error> {
    db.prepare_cached("DELETE FROM staging_owners WHERE owner=?1")?
        .execute([owner])?;
    Ok(())
}

/// Deletes every owner and its rows: at start, nothing that staged them runs any more.
pub(super) fn clear(db: &Connection) -> Result<(), Error> {
    db.execute("DELETE FROM staging_owners", [])?;
    Ok(())
}

/// Stages the tickets of `sprint` on `board` under `owner`, a page at a time as the tracker
/// lists them: those in the board's statuses, or with `every_status` all of them.
pub(super) async fn stage_sprint_tickets(
    core: &Core,
    tracker: &dyn IssueTrackerConnection,
    owner: i64,
    board: &BoardScope,
    sprint: &SprintId,
    every_status: bool,
) -> Result<(), Error> {
    let mut next = None;
    loop {
        let page = if every_status {
            tracker
                .sprint_tickets(board.clone(), sprint.clone(), next)
                .await?
        } else {
            tracker
                .issues(board.clone(), Some(sprint.clone()), next, 100)
                .await?
        };
        let keys = serde_json::to_string(
            &page
                .items
                .iter()
                .map(|ticket| ticket.key.as_str())
                .collect::<Vec<_>>(),
        )
        .map_err(|_| Error::Internal)?;
        let (board_id, sprint_id) = (board.selection.board_id.to_string(), sprint.to_string());
        core.store()
            .write(move |tx| {
                tx.prepare_cached(
                    "INSERT INTO staged_sprint_tickets(owner,board_id,sprint_id,ticket_key)
                     SELECT ?1,?2,?3,k.value FROM json_each(?4) k
                     WHERE true ON CONFLICT DO NOTHING",
                )?
                .execute(params![owner, board_id, sprint_id, keys])?;
                Ok::<_, Error>(())
            })
            .await?;
        let Some(position) = page.continuation else {
            return Ok(());
        };
        next = Some(position);
    }
}
