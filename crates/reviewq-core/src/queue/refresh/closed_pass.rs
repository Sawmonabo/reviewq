//! The refresh's closed pass over one project: for the board tickets no open merge request
//! named, the merge requests of its stored history that name them, brought up to date first,
//! read a page of candidates at a time and staged as they are confirmed.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use reviewq_protocol::ids::numbers::Revision;
use reviewq_utils::text::with_full_stop;
use rusqlite::{Connection, OptionalExtension, params};

use super::open_pass::{StagedWatch, needed, place, stage_reviews, verify_changes};
use crate::error::ProblemKind;
use crate::providers::git_hosting::provider::HistoryCandidate;
use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::queue::history::{Changes, HISTORY_PAGES, HistorySource, SPARE_PAGES, catch_up};
use crate::rows::{parse, text};
use crate::{Core, Error};

/// As many candidates as one read of the stored history hands over to be confirmed.
const BATCH: i64 = 100;

/// The closed pass over `project`, for the tickets of its boards staged under `owner` that the
/// open pass matched none of. Its stored history is brought up to date first, and the merge
/// requests that scan read open naming one of them are staged as they are now: one still open
/// was reopened after the open pass ran. Then each closed or merged one the history holds
/// naming one is read again and staged if it still does. With no such ticket the answer needs
/// no history, so the refresh only moves it on by [`SPARE_PAGES`], and a failure there is
/// written to the service log. It answers `false` when the history was read to its page budget
/// first: those tickets are staged as waiting, and keep what the last refresh published.
pub(super) async fn closed_pass(
    core: &Core,
    source: HistorySource<'_>,
    owner: i64,
    project: &ConfiguredProject,
    settings: Revision,
) -> Result<bool, Error> {
    let (origin, id) = place(project);
    let wanted = {
        let (origin, id) = (origin.clone(), id.clone());
        core.store()
            .read(move |db| any_wanted(db, owner, &origin, &id))
            .await?
    };
    if !wanted {
        let read = catch_up(
            core,
            source,
            project,
            Some(settings),
            &mut Changes::new(HashSet::new()),
            SPARE_PAGES,
            &AtomicBool::new(false),
        )
        .await;
        if let Err(error) = read
            && error.kind() != Some(ProblemKind::Unfinished)
        {
            eprintln!(
                "The refresh left the history of {} project {} as it stood. {}",
                source.short_name,
                project.project_id,
                with_full_stop(&error.to_string())
            );
        }
        return Ok(true);
    }
    let mut watch = StagedWatch {
        core,
        owner,
        project,
        open_pass: false,
    };
    let caught = catch_up(
        core,
        source,
        project,
        Some(settings),
        &mut watch,
        HISTORY_PAGES,
        &AtomicBool::new(false),
    )
    .await;
    match caught {
        Ok(()) => {}
        Err(error) if error.kind() == Some(ProblemKind::Unfinished) => {
            core.store()
                .write(move |tx| wait(tx, owner, &origin, &id))
                .await?;
            return Ok(false);
        }
        Err(error) => return Err(error),
    }
    verify_changes(core, source.listing, owner, project, false).await?;
    let mut after = String::new();
    loop {
        let (origin, id, from) = (origin.clone(), id.clone(), after.clone());
        let batch = core
            .store()
            .read(move |db| candidates(db, owner, &origin, &id, &from))
            .await?
            .ok_or(Error::StaleRevision)?;
        let Some(last) = batch.last() else {
            return Ok(true);
        };
        after = last.iid.to_string();
        let found = source
            .listing
            .verify_history_candidates(project.clone(), batch)
            .await?;
        stage_reviews(core, owner, found, true, false).await?;
    }
}

/// The SQL rows of the board tickets of the project `?2`,`?3` staged under `?1` that no open
/// merge request named.
fn wanted_tickets() -> String {
    let needed = needed("i", false);
    format!(
        "staged_board_projects b JOIN staged_issues i ON (i.owner,i.board_id)=(b.owner,b.board_id)
         WHERE (b.owner,b.origin,b.project_id)=(?1,?2,?3) AND {needed}"
    )
}

fn any_wanted(db: &Connection, owner: i64, origin: &str, project: &str) -> Result<bool, Error> {
    let tickets = wanted_tickets();
    Ok(db
        .prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM {tickets})"))?
        .query_row(params![owner, origin, project], |row| row.get(0))?)
}

/// Stages the tickets the pass was for as waiting on the project's unread history, and forgets
/// what its scan noted.
fn wait(db: &Connection, owner: i64, origin: &str, project: &str) -> Result<(), Error> {
    let tickets = wanted_tickets();
    let args = params![owner, origin, project];
    db.prepare_cached(&format!(
        "INSERT INTO staged_waiting(owner,board_id,ticket_key)
         SELECT ?1,i.board_id,i.ticket_key FROM {tickets} ON CONFLICT DO NOTHING"
    ))?
    .execute(args)?;
    db.prepare_cached("DELETE FROM staged_changes WHERE (owner,origin,project_id)=(?1,?2,?3)")?
        .execute(args)?;
    Ok(())
}

/// Up to a page of the closed and merged merge requests the stored history of the project holds
/// after the IID `after`, in IID order, that name a ticket the pass is for and are not staged
/// already, each with those tickets. `None` while the history is not valid.
fn candidates(
    db: &Connection,
    owner: i64,
    origin: &str,
    project: &str,
    after: &str,
) -> Result<Option<Vec<HistoryCandidate>>, Error> {
    let valid = db
        .prepare_cached("SELECT 1 FROM project_history WHERE (origin,project_id,valid)=(?1,?2,1)")?
        .query_row(params![origin, project], |_| Ok(()))
        .optional()?;
    if valid.is_none() {
        return Ok(None);
    }
    let needed = needed("i", false);
    let mut query = db.prepare_cached(&format!(
        "SELECT m.iid,json_group_array(m.ticket_key),r.updated_at_ms
         FROM project_history_keys m JOIN project_history_rows r USING(origin,project_id,iid)
         WHERE (m.origin,m.project_id)=(?2,?3) AND m.iid>?4
           AND EXISTS (SELECT 1 FROM staged_issues i JOIN staged_board_projects b
               ON (b.owner,b.board_id,b.origin,b.project_id)=(i.owner,i.board_id,?2,?3)
             WHERE (i.owner,i.ticket_key)=(?1,m.ticket_key) AND {needed})
           AND NOT EXISTS (SELECT 1 FROM staged_reviews s
             WHERE (s.owner,s.origin,s.project_id,s.iid)=(?1,m.origin,m.project_id,m.iid))
         GROUP BY m.iid ORDER BY m.iid LIMIT ?5"
    ))?;
    let mut rows = query.query(params![owner, origin, project, after, BATCH])?;
    let mut batch = Vec::new();
    while let Some(row) = rows.next()? {
        let named: Vec<String> =
            serde_json::from_str(text(row, 1)?).map_err(|_| Error::Internal)?;
        batch.push(HistoryCandidate {
            iid: parse(text(row, 0)?)?,
            keys: named
                .iter()
                .map(|key| parse(key))
                .collect::<Result<_, _>>()?,
            updated_at_ms: row.get(2)?,
        });
    }
    Ok(Some(batch))
}
