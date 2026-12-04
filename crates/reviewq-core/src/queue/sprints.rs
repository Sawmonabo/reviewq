//! Loading the sprints the reviewer chose: what is not loaded yet, its issues staged page by
//! page, and one write.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{BoardId, SprintId};
use reviewq_protocol::reply::Success;
use rusqlite::{Connection, params};

use super::Queue;
use super::list::SprintPair;
use super::staging::{self, StagingKind, stage_sprint_tickets};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::issue_trackers::provider::{
    IssueTrackerConnection, IssueTrackerIdKind, ScopedSprint,
};
use crate::rows::parsed;
use crate::settings;
use crate::settings::workspace::WorkspaceScope;

impl Queue<'_> {
    /// Loads the chosen sprints not loaded yet and answers every loaded sprint. A sprint
    /// another request is loading is waited for; other sprints load at the same time.
    pub async fn load_sprints(
        &self,
        actor: Actor,
        query: dto::sprints::LoadSprintsRequest,
    ) -> Result<dto::sprints::LoadSprintsResponse, Error> {
        if query.pairs.is_empty() || query.pairs.len() > 32 {
            return Err(Error::InvalidRequest);
        }
        let pairs = {
            let ids = settings::provider_ids(self.core)?;
            query
                .pairs
                .into_iter()
                .map(|pair| {
                    ids.exact_tracker(IssueTrackerIdKind::Board, pair.board_id.as_str())?;
                    ids.exact_tracker(IssueTrackerIdKind::Sprint, pair.sprint_id.as_str())?;
                    Ok(SprintPair {
                        board: pair.board_id,
                        sprint: pair.sprint_id,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?
        };
        let expected = query.expected_revision;
        // A pair another request is loading is waited for, however long its load takes.
        let _permits = self.pair_locks(&pairs).await?;
        let active = self.core.settings().connections().await?;
        if active.revision != expected {
            return Err(Error::StaleRevision);
        }
        let missing = unloaded_sprints(self.core, actor.clone(), expected, pairs)
            .await?
            .value;
        let owner = if missing.is_empty() {
            None
        } else {
            let source = active.tickets.ok_or(Error::Unavailable)?;
            let owner = staging::open(self.core, StagingKind::SprintLoad).await?;
            let staged =
                stage_sprint_pairs(self.core, source.as_ref(), &active.scope, owner, missing).await;
            if let Err(error) = staged {
                let _ = staging::discard(self.core, owner).await;
                return Err(error);
            }
            Some(owner)
        };
        let saved = publish_sprints(self.core, actor, expected, owner).await;
        if saved.is_err()
            && let Some(owner) = owner
        {
            let _ = staging::discard(self.core, owner).await;
        }
        let saved = saved?;
        let loaded_pairs = saved.value.into_iter().map(project).collect();
        Ok(Success {
            data: dto::sprints::LoadedSprints {
                settings_revision: expected,
                loaded_pairs,
            },
            cursor: saved.cursor,
        })
    }

    /// Holds the load lock of each of `pairs`, taken in pair order so two requests never wait
    /// on each other. Locks no request holds any more are dropped first.
    async fn pair_locks(
        &self,
        pairs: &[SprintPair],
    ) -> Result<Vec<tokio::sync::OwnedMutexGuard<()>>, Error> {
        let locks = {
            let mut held = self
                .core
                .0
                .queue
                .sprint_loads
                .lock()
                .map_err(|_| Error::Internal)?;
            held.retain(|_, lock| Arc::strong_count(lock) > 1);
            pairs
                .iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|pair| held.entry(pair.clone()).or_default().clone())
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for lock in locks {
            guards.push(lock.lock_owned().await);
        }
        Ok(guards)
    }
}

/// A sprint pair as the API names it.
pub(super) fn project(pair: SprintPair) -> dto::sprints::SprintPair {
    dto::sprints::SprintPair {
        board_id: pair.board,
        sprint_id: pair.sprint,
    }
}

async fn unloaded_sprints(
    core: &Core,
    actor: Actor,
    settings: Revision,
    pairs: Vec<SprintPair>,
) -> Result<Snapshot<Vec<SprintPair>>, Error> {
    actor.require_operator()?;
    core.store()
        .read(move |db| snapshot(db, unloaded(db, settings, pairs)?))
        .await
}

/// Saves the sprints staged under `owner` that are still not loaded, with their tickets, in one
/// write that deletes what `owner` staged.
async fn publish_sprints(
    core: &Core,
    actor: Actor,
    settings: Revision,
    owner: Option<i64>,
) -> Result<Snapshot<Vec<SprintPair>>, Error> {
    actor.require_operator()?;
    core.store()
        .write(move |tx| {
            if let Some(owner) = owner {
                let missing = unloaded(tx, settings, staged_pairs(tx, owner)?)?;
                if !missing.is_empty() {
                    insert(tx, owner, missing)?;
                    super::advance(tx)?;
                    crate::events::record(tx, &[ResourceKey::Queue])?;
                }
                staging::close(tx, owner)?;
            } else if settings::revision(tx)? != settings {
                return Err(Error::StaleRevision);
            }
            snapshot(tx, loaded_pairs(tx)?)
        })
        .await
}

/// Stages under `owner` each of `pairs` the board lists, with its label and its tickets a page
/// at a time. The board's sprint list is read until every pair is found or the list ends: a
/// pair the board does not list is `NotFound`.
async fn stage_sprint_pairs(
    core: &Core,
    source: &dyn IssueTrackerConnection,
    scope: &WorkspaceScope,
    owner: i64,
    pairs: Vec<SprintPair>,
) -> Result<(), Error> {
    let mut requested = BTreeMap::<BoardId, BTreeSet<SprintId>>::new();
    for pair in pairs {
        requested.entry(pair.board).or_default().insert(pair.sprint);
    }
    for (board, mut ids) in requested {
        let binding = scope
            .boards
            .iter()
            .find(|item| {
                item.selection.board_id == board
                    && item.selection.enabled
                    && item.board_type == BoardType::Scrum
            })
            .ok_or(Error::NotFound)?;
        let mut position = None;
        while !ids.is_empty() {
            let page = source.sprints(board.clone(), position, true).await?;
            for sprint in page.items {
                if sprint.board != board {
                    return Err(Error::Conflict);
                }
                if !ids.remove(&sprint.id) {
                    continue;
                }
                stage_sprint_tickets(core, source, owner, binding, &sprint.id, false).await?;
                stage_label(core, owner, &sprint).await?;
            }
            if ids.is_empty() {
                break;
            }
            position = Some(page.next.ok_or(Error::NotFound)?);
        }
    }
    Ok(())
}

async fn stage_label(core: &Core, owner: i64, sprint: &ScopedSprint) -> Result<(), Error> {
    let row = (
        sprint.board.to_string(),
        sprint.id.to_string(),
        sprint.label.clone(),
    );
    core.store()
        .write(move |tx| {
            tx.prepare_cached(
                "INSERT INTO staged_loaded_sprints(owner,board_id,sprint_id,label,retired)
                 VALUES(?1,?2,?3,?4,0) ON CONFLICT DO NOTHING",
            )?
            .execute(params![owner, row.0, row.1, row.2])?;
            Ok(())
        })
        .await
}

/// Saves each of `missing` from what `owner` staged: the sprint with its label, and its tickets.
fn insert(db: &Connection, owner: i64, missing: Vec<SprintPair>) -> Result<(), Error> {
    let mut add = db.prepare_cached(
        "INSERT INTO loaded_sprints(board_id,sprint_id,label)
         SELECT board_id,sprint_id,label FROM staged_loaded_sprints
         WHERE (owner,board_id,sprint_id)=(?1,?2,?3)",
    )?;
    let mut link = db.prepare_cached(
        "INSERT INTO loaded_sprint_issues(board_id,sprint_id,ticket_key)
         SELECT board_id,sprint_id,ticket_key FROM staged_sprint_tickets
         WHERE (owner,board_id,sprint_id)=(?1,?2,?3)",
    )?;
    for pair in missing {
        let args = params![owner, pair.board.as_str(), pair.sprint.as_str()];
        add.execute(args)?;
        link.execute(args)?;
    }
    Ok(())
}

/// The sprint pairs staged under `owner`.
fn staged_pairs(db: &Connection, owner: i64) -> Result<Vec<SprintPair>, Error> {
    let mut statement =
        db.prepare_cached("SELECT board_id,sprint_id FROM staged_loaded_sprints WHERE owner=?1")?;
    let mut rows = statement.query([owner])?;
    let mut pairs = Vec::new();
    while let Some(row) = rows.next()? {
        pairs.push(SprintPair {
            board: parsed(row, 0)?,
            sprint: parsed(row, 1)?,
        });
    }
    Ok(pairs)
}

fn unloaded(
    db: &Connection,
    settings: Revision,
    pairs: Vec<SprintPair>,
) -> Result<Vec<SprintPair>, Error> {
    if settings::revision(db)? != settings {
        return Err(Error::StaleRevision);
    }
    if pairs.len() > 32 {
        return Err(Error::InvalidRequest);
    }
    let mut current = loaded_pairs(db)?.into_iter().collect::<BTreeSet<_>>();
    let mut exists=db.prepare_cached("SELECT EXISTS(SELECT 1 FROM settings_boards WHERE board_id=?1 AND enabled=1 AND kind='scrum')")?;
    let mut missing = Vec::new();
    for pair in pairs {
        if !exists.query_row([pair.board.as_str()], |row| row.get::<_, bool>(0))? {
            return Err(Error::NotFound);
        }
        if current.insert(pair.clone()) {
            missing.push(pair);
        }
    }
    if current.len() > 32 {
        return Err(Error::Conflict);
    }
    Ok(missing)
}

fn loaded_pairs(db: &Connection) -> Result<Vec<SprintPair>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT board_id,sprint_id FROM loaded_sprints
         ORDER BY length(board_id),board_id,length(sprint_id),sprint_id",
    )?;
    let mut rows = statement.query([])?;
    let mut pairs = Vec::new();
    while let Some(row) = rows.next()? {
        pairs.push(SprintPair {
            board: parsed(row, 0)?,
            sprint: parsed(row, 1)?,
        });
    }
    Ok(pairs)
}
