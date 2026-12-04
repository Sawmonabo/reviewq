//! The scoped collection: the boards' issues and sprints, and the merge requests that name them,
//! staged under the refresh's owner as each page is read.

use futures_util::stream::{self, StreamExt};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use rusqlite::{Connection, params};
use serde_json::Value;

use super::RefreshAttempt;
use super::board_reads::stage_board;
use super::closed_pass::closed_pass;
use super::open_pass::{open_pass, place, review_json, stage_reviews};
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{Listed, ReviewList, ReviewListing};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::git_hosting::update_seek::UpdateSeek;
use crate::providers::issue_trackers::provider::IssueTrackerConnection;
use crate::queue::history::HistorySource;
use crate::queue::reviews::row_identity;
use crate::queue::staging::stage_sprint_tickets;
use crate::settings::workspace::WorkspaceScope;
use crate::settings::{self, git_hosting, issue_tracker};
use crate::{Core, Error};

/// As many kept reviews as one read hands over to be read again.
const RETAINED_BATCH: i64 = 500;

/// As many merge requests as are read on their own at a time: as many requests as ReviewQ
/// sends the Git host at once.
const AT_ONCE: usize = 4;

/// A merge request the Git host confirmed names `keys`.
pub struct MatchedReview {
    pub identity: MrIdentity,
    /// As read now; `None` in a state ReviewQ does not know, where it keeps what was stored.
    pub review: Option<ReviewSource>,
    pub keys: Vec<TicketKey>,
}

/// Stages a complete compact scope under `owner` before publishing any discovered row, and
/// says whether a project's history was read to its page budget before it ended.
pub(super) async fn collect(
    core: &Core,
    listing: &dyn ReviewListing,
    tracker: &dyn IssueTrackerConnection,
    scope: &WorkspaceScope,
    projects: Vec<ConfiguredProject>,
    attempt: RefreshAttempt,
    owner: i64,
) -> Result<bool, Error> {
    // A refusal from a refresh's read is named as its provider's for the stored failure.
    let hosting = git_hosting(core)?.descriptor();
    let history = HistorySource {
        listing,
        texts: hosting.texts,
        short_name: hosting.short_name,
    };
    let tracker_texts = issue_tracker(core)?.descriptor().texts;
    let by_git_hosting = |error: Error| error.refused_by(hosting.texts);
    let by_issue_tracker = |error: Error| error.refused_by(tracker_texts);
    for board in scope.boards.iter().filter(|board| board.selection.enabled) {
        stage_board(core, tracker, owner, scope, &projects, board)
            .await
            .map_err(by_issue_tracker)?;
    }
    let mut linked = Vec::new();
    for project in &projects {
        let (origin, id) = place(project);
        let (board, ticket) = core
            .store()
            .read(move |db| project_scope(db, owner, &origin, &id))
            .await?;
        if ticket {
            open_pass(core, history, owner, project)
                .await
                .map_err(by_git_hosting)?;
        }
        if board {
            linked.push(project);
        }
    }
    let mut catching_up = false;
    for project in linked {
        // Run with no ticket left too: that moves the stored history on a little, so lookups
        // find it nearer current, and never holds the refresh back.
        let read = closed_pass(core, history, owner, project, attempt.settings_revision)
            .await
            .map_err(by_git_hosting)?;
        catching_up |= !read;
    }
    stage_retained(core, listing, owner, attempt)
        .await
        .map_err(by_git_hosting)?;
    stage_loaded_sprints(core, tracker, owner, scope, attempt).await?;
    Ok(catching_up)
}

/// Stages every merge request of `projects` as discovered, as a refresh with no issue tracker
/// reads them: each list read oldest update first, each merge request once as last listed. One
/// in a state ReviewQ does not know keeps its last stored state.
pub(super) async fn scan(
    core: &Core,
    listing: &dyn ReviewListing,
    projects: Vec<ConfiguredProject>,
    owner: i64,
) -> Result<(), Error> {
    let texts = git_hosting(core)?.descriptor().texts;
    let by_git_hosting = |error: Error| error.refused_by(texts);
    for project in projects {
        let path = listing
            .project_path(project.clone())
            .await
            .map_err(by_git_hosting)?;
        let mut seek = UpdateSeek::new(None);
        loop {
            let page = listing
                .review_page(project.clone(), path.clone(), ReviewList::All, seek)
                .await
                .map_err(by_git_hosting)?;
            seek = page.next;
            let mut rows = Vec::new();
            let mut headless = Vec::new();
            let mut unknown = Vec::new();
            for row in page.rows {
                match row.listed {
                    Listed::Review(review) => rows.push(review_json(&review, &[])),
                    Listed::HeadMissing(_) => headless.push(MrIdentity::new(
                        project.origin.clone(),
                        project.project_id.clone(),
                        row.iid,
                    )),
                    Listed::UnknownState => unknown.push(row.iid.to_string()),
                }
            }
            let reads: Vec<_> = headless
                .iter()
                .map(|identity| listing.review(identity.clone()))
                .collect();
            let mut reads = stream::iter(reads)
                .buffered(AT_ONCE)
                .zip(stream::iter(headless));
            while let Some((read, identity)) = reads.next().await {
                match read {
                    Ok(Some(review)) => rows.push(review_json(&review, &[])),
                    Ok(None) => unknown.push(identity.iid().to_string()),
                    Err(Error::NotFound) => {}
                    Err(error) => return Err(by_git_hosting(error)),
                }
            }
            let rows = Value::Array(rows).to_string();
            let unknown = (!unknown.is_empty())
                .then(|| serde_json::to_string(&unknown))
                .transpose()
                .map_err(|_| Error::Internal)?;
            let (origin, id) = place(&project);
            core.store()
                .write(move |tx| {
                    tx.prepare_cached(
                        "INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,
                           head_sha,state,updated_at_ms,author_id,author_username,draft,discovered)
                         SELECT ?1,r.value->>'origin',r.value->>'project_id',r.value->>'iid',
                           r.value->>'path',r.value->>'title',r.value->>'head',r.value->>'state',
                           r.value->>'updated',r.value->>'author_id',r.value->>'author',
                           r.value->>'draft',1
                         FROM json_each(?2) r WHERE true
                         ON CONFLICT DO UPDATE SET project_path=excluded.project_path,
                           title=excluded.title,head_sha=excluded.head_sha,state=excluded.state,
                           updated_at_ms=excluded.updated_at_ms,author_id=excluded.author_id,
                           author_username=excluded.author_username,draft=excluded.draft",
                    )?
                    .execute(params![owner, rows])?;
                    // One in a state ReviewQ does not know keeps its last stored state.
                    let Some(unknown) = unknown else {
                        return Ok(());
                    };
                    tx.prepare_cached(
                        "INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,
                           head_sha,state,updated_at_ms,author_id,author_username,draft,discovered)
                         SELECT ?1,s.origin,s.project_id,s.iid,s.project_path,s.title,s.head_sha,
                           s.state,s.updated_at_ms,s.author_id,s.author_username,s.draft,1
                         FROM json_each(?4) u CROSS JOIN reviews s
                           ON (s.origin,s.project_id,s.iid)=(?2,?3,u.value)
                         WHERE true ON CONFLICT DO NOTHING",
                    )?
                    .execute(params![owner, origin, id, unknown])?;
                    Ok::<_, Error>(())
                })
                .await?;
            if !page.more {
                break;
            }
        }
    }
    Ok(())
}

/// Whether `project` is one of a staged board's, and whether such a board staged a ticket.
fn project_scope(
    db: &Connection,
    owner: i64,
    origin: &str,
    project: &str,
) -> Result<(bool, bool), Error> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM staged_board_projects
                           WHERE (owner,origin,project_id)=(?1,?2,?3)),
                    EXISTS(SELECT 1 FROM staged_board_projects b JOIN staged_issues i
                             ON (i.owner,i.board_id)=(b.owner,b.board_id)
                           WHERE (b.owner,b.origin,b.project_id)=(?1,?2,?3))",
        )?
        .query_row(params![owner, origin, project], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?)
}

/// Stages each review the reviewer keeps that is not merged and not staged already, read again
/// a batch at a time, as kept rather than discovered. One the Git host no longer has is left
/// out, and one in a state ReviewQ does not know keeps its stored row.
async fn stage_retained(
    core: &Core,
    listing: &dyn ReviewListing,
    owner: i64,
    attempt: RefreshAttempt,
) -> Result<(), Error> {
    let mut after = String::new();
    loop {
        let from = after.clone();
        let (last, kept) = core
            .store()
            .read(move |db| {
                if settings::revision(db)? != attempt.settings_revision {
                    return Err(Error::StaleRevision);
                }
                retained(db, owner, &from)
            })
            .await?;
        let Some(last) = last else {
            return Ok(());
        };
        after = last;
        let reads: Vec<_> = kept
            .iter()
            .map(|identity| listing.review(identity.clone()))
            .collect();
        let mut reads = stream::iter(reads)
            .buffered(AT_ONCE)
            .zip(stream::iter(kept));
        let mut found = Vec::new();
        while let Some((read, identity)) = reads.next().await {
            match read {
                // One in a state ReviewQ does not know is kept as stored.
                Ok(review) => found.push(MatchedReview {
                    identity,
                    review,
                    keys: Vec::new(),
                }),
                Err(Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        stage_reviews(core, owner, found, false, false).await?;
    }
}

/// Up to a batch of the kept reviews after the review ID `after` that the refresh reads again,
/// those not staged already, and the last review ID of the batch.
fn retained(
    db: &Connection,
    owner: i64,
    after: &str,
) -> Result<(Option<String>, Vec<MrIdentity>), Error> {
    let mut query = db.prepare_cached(
        "SELECT r.review_id,r.origin,r.project_id,r.iid FROM reviews AS r
         WHERE r.review_id>?2
         AND r.origin=(SELECT origin FROM connections WHERE kind='git_hosting')
         AND r.state<>?4
         AND EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id)
         AND NOT EXISTS (SELECT 1 FROM staged_reviews q
           WHERE (q.owner,q.origin,q.project_id,q.iid)=(?1,r.origin,r.project_id,r.iid))
         ORDER BY r.review_id LIMIT ?3",
    )?;
    let mut rows = query.query(params![
        owner,
        after,
        RETAINED_BATCH,
        MergeRequestState::Merged.as_str()
    ])?;
    let mut last = None;
    let mut kept = Vec::new();
    while let Some(row) = rows.next()? {
        last = Some(row.get::<_, String>(0)?);
        kept.push(row_identity(row, 1)?);
    }
    Ok((last, kept))
}

/// Stages each loaded sprint's tickets: from the active sprints the boards were read with, or
/// read again. One whose board is no longer an enabled scrum board, or that the tracker no
/// longer lists, is staged as retired. One whose read fails otherwise keeps what it holds.
async fn stage_loaded_sprints(
    core: &Core,
    tracker: &dyn IssueTrackerConnection,
    owner: i64,
    scope: &WorkspaceScope,
    attempt: RefreshAttempt,
) -> Result<(), Error> {
    for sprint in core.queue().loaded_sprint_catalog(attempt).await? {
        let board = scope.boards.iter().find(|board| {
            board.selection.enabled
                && board.board_type == BoardType::Scrum
                && board.selection.board_id == sprint.board
        });
        let row = (
            sprint.board.to_string(),
            sprint.id.to_string(),
            sprint.label.clone(),
        );
        let Some(board) = board else {
            core.store()
                .write(move |tx| loaded(tx, owner, row, true))
                .await?;
            continue;
        };
        let active = {
            let row = row.clone();
            core.store()
                .write(move |tx| from_active(tx, owner, row))
                .await?
        };
        if active {
            continue;
        }
        let read = stage_sprint_tickets(core, tracker, owner, board, &sprint.id, false).await;
        let retired = match read {
            Ok(()) => false,
            Err(Error::NotFound) => true,
            Err(error @ Error::StaleRevision) => return Err(error),
            Err(_) => {
                core.store()
                    .write(move |tx| forget_tickets(tx, owner, &row.0, &row.1))
                    .await?;
                continue;
            }
        };
        core.store()
            .write(move |tx| {
                if retired {
                    forget_tickets(tx, owner, &row.0, &row.1)?;
                }
                loaded(tx, owner, row, retired)
            })
            .await?;
    }
    Ok(())
}

/// Stages a loaded sprint, read again or `retired`.
fn loaded(
    db: &Connection,
    owner: i64,
    (board, sprint, label): (String, String, String),
    retired: bool,
) -> Result<(), Error> {
    db.prepare_cached(
        "INSERT INTO staged_loaded_sprints(owner,board_id,sprint_id,label,retired)
         VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
    )?
    .execute(params![owner, board, sprint, label, retired])?;
    Ok(())
}

/// Stages a loaded sprint that is one of the active sprints the boards were read with, with the
/// members that read staged, and says whether it was one.
fn from_active(db: &Connection, owner: i64, row: (String, String, String)) -> Result<bool, Error> {
    let active: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM staged_sprints WHERE (owner,board_id,sprint_id)=(?1,?2,?3))",
        )?
        .query_row(params![owner, row.0, row.1], |row| row.get(0))?;
    if !active {
        return Ok(false);
    }
    db.prepare_cached(
        "INSERT INTO staged_sprint_tickets(owner,board_id,sprint_id,ticket_key)
         SELECT owner,board_id,sprint_id,ticket_key FROM staged_issue_sprints
         WHERE (owner,board_id)=(?1,?2) AND sprint_id=?3 ON CONFLICT DO NOTHING",
    )?
    .execute(params![owner, row.0, row.1])?;
    loaded(db, owner, row, false)?;
    Ok(true)
}

fn forget_tickets(db: &Connection, owner: i64, board: &str, sprint: &str) -> Result<(), Error> {
    db.prepare_cached(
        "DELETE FROM staged_sprint_tickets WHERE (owner,board_id,sprint_id)=(?1,?2,?3)",
    )?
    .execute(params![owner, board, sprint])?;
    Ok(())
}
