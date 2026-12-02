//! Loading the sprints the reviewer chose: what is not loaded yet, its issues, and one write.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::reply::Success;
use reviewq_utils::wait;
use rusqlite::{Connection, params};

use super::list::SprintPair;
use super::{LOCK_WAIT, Queue};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::issue_trackers::provider::{IssueTrackerConnection, ScopedSprint};
use crate::settings::workspace::WorkspaceScope;
use crate::settings::{self, RuntimeSources};

pub struct LoadedSprint {
    pub sprint: ScopedSprint,
    pub tickets: BTreeSet<TicketKey>,
}

pub trait SprintStore: Send + Sync {
    fn unloaded_sprints(
        &self,
        actor: Actor,
        settings: Revision,
        pairs: Vec<SprintPair>,
    ) -> BoxFuture<'_, Result<Snapshot<Vec<SprintPair>>, Error>>;
    fn publish_sprints(
        &self,
        actor: Actor,
        settings: Revision,
        loaded: Vec<LoadedSprint>,
    ) -> BoxFuture<'_, Result<Snapshot<Vec<SprintPair>>, Error>>;
}

impl SprintStore for Core {
    fn unloaded_sprints(
        &self,
        actor: Actor,
        settings: Revision,
        pairs: Vec<SprintPair>,
    ) -> BoxFuture<'_, Result<Snapshot<Vec<SprintPair>>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .read(move |db| snapshot(db, unloaded(db, settings, pairs)?))
                .await
        })
    }

    fn publish_sprints(
        &self,
        actor: Actor,
        settings: Revision,
        loaded: Vec<LoadedSprint>,
    ) -> BoxFuture<'_, Result<Snapshot<Vec<SprintPair>>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .write(move |tx| {
                    let pairs = loaded
                        .iter()
                        .map(|entry| SprintPair {
                            board: entry.sprint.board,
                            sprint: entry.sprint.id,
                        })
                        .collect::<Vec<_>>();
                    let missing = unloaded(tx, settings, pairs)?
                        .into_iter()
                        .collect::<BTreeSet<_>>();
                    if !missing.is_empty() {
                        insert(tx, loaded, missing)?;
                        super::advance(tx)?;
                        crate::events::record(tx, &[ResourceKey::Queue])?;
                    }
                    snapshot(tx, loaded_pairs(tx)?)
                })
                .await
        })
    }
}

impl Queue<'_> {
    /// Loads the chosen sprints not loaded yet, one load at a time, and answers every loaded
    /// sprint.
    pub async fn load_sprints(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        query: dto::sprints::LoadSprintsRequest,
    ) -> Result<dto::sprints::LoadSprintsResponse, Error> {
        if query.pairs.is_empty() || query.pairs.len() > 32 {
            return Err(Error::InvalidRequest);
        }
        let expected = query.expected_revision;
        let _permit = wait::until(
            tokio::time::Instant::now() + LOCK_WAIT,
            self.core.0.queue.sprint_load.lock(),
        )
        .await
        .map_err(|_| Error::Busy)?;
        let active = sources.current().await?;
        if active.revision != expected {
            return Err(Error::StaleRevision);
        }
        let pairs = query
            .pairs
            .into_iter()
            .map(|pair| SprintPair {
                board: pair.board_id.get(),
                sprint: pair.sprint_id.get(),
            })
            .collect();
        let missing = self
            .core
            .unloaded_sprints(actor.clone(), expected, pairs)
            .await?
            .value;
        let loaded = if missing.is_empty() {
            Vec::new()
        } else {
            let source = active.tickets.ok_or(Error::Unavailable)?;
            collect_sprint_pairs(source.as_ref(), &active.scope, missing).await?
        };
        let saved = self.core.publish_sprints(actor, expected, loaded).await?;
        let loaded_pairs = saved
            .value
            .into_iter()
            .map(project)
            .collect::<Result<_, _>>()?;
        Ok(Success {
            data: dto::sprints::LoadedSprints {
                settings_revision: expected,
                loaded_pairs,
            },
            cursor: saved.cursor,
        })
    }
}

/// A sprint pair as the API names it.
pub(super) fn project(pair: SprintPair) -> Result<dto::sprints::SprintPair, Error> {
    Ok(dto::sprints::SprintPair {
        board_id: UpstreamIdDto::try_from(pair.board).map_err(|_| Error::Internal)?,
        sprint_id: UpstreamIdDto::try_from(pair.sprint).map_err(|_| Error::Internal)?,
    })
}

async fn collect_sprint_pairs(
    source: &dyn IssueTrackerConnection,
    scope: &WorkspaceScope,
    pairs: Vec<SprintPair>,
) -> Result<Vec<LoadedSprint>, Error> {
    let mut requested = BTreeMap::<u64, BTreeSet<u64>>::new();
    for pair in pairs {
        requested.entry(pair.board).or_default().insert(pair.sprint);
    }
    let mut loaded = Vec::new();
    let mut total = 0;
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
        let mut offset = 0;
        for _ in 0..2000 {
            let page = source.sprints(board, offset, true).await?;
            for sprint in page.items {
                if sprint.board != board {
                    return Err(Error::Conflict);
                }
                if !ids.remove(&sprint.id) {
                    continue;
                }
                let keys = super::refresh::scoped_issues(source, binding, Some(sprint.id))
                    .await?
                    .into_keys()
                    .collect::<BTreeSet<_>>();
                total += keys.len();
                if total > 16_384 {
                    return Err(Error::PayloadTooLarge);
                }
                loaded.push(LoadedSprint {
                    sprint,
                    tickets: keys,
                });
            }
            if ids.is_empty() {
                break;
            }
            let Some(next) = page.next else {
                return Err(Error::NotFound);
            };
            if next <= offset {
                return Err(Error::Conflict);
            }
            offset = next;
        }
        if !ids.is_empty() {
            return Err(Error::PayloadTooLarge);
        }
    }
    Ok(loaded)
}

fn insert(
    db: &Connection,
    loaded: Vec<LoadedSprint>,
    missing: BTreeSet<SprintPair>,
) -> Result<(), Error> {
    let mut members: usize = db
        .query_row("SELECT count(*) FROM loaded_sprint_issues", [], |row| {
            row.get::<_, i64>(0)
        })?
        .try_into()
        .map_err(|_| Error::Internal)?;
    let mut add = db.prepare_cached("INSERT INTO loaded_sprints VALUES(?1,?2,?3)")?;
    let mut link = db.prepare_cached("INSERT INTO loaded_sprint_issues VALUES(?1,?2,?3)")?;
    for entry in loaded {
        let pair = SprintPair {
            board: entry.sprint.board,
            sprint: entry.sprint.id,
        };
        if !missing.contains(&pair) {
            continue;
        }
        members = members.saturating_add(entry.tickets.len());
        if members > 16_384 {
            return Err(Error::PayloadTooLarge);
        }
        let (board, id) = numbers(pair)?;
        add.execute(params![board, id, entry.sprint.label])?;
        for ticket in entry.tickets {
            link.execute(params![board, id, ticket.as_str()])?;
        }
    }
    Ok(())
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
        let (board, _) = numbers(pair)?;
        if !exists.query_row([board], |row| row.get::<_, bool>(0))? {
            return Err(Error::NotFound);
        }
        if current.insert(pair) {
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
        "SELECT board_id,sprint_id FROM loaded_sprints ORDER BY board_id,sprint_id",
    )?;
    let mut rows = statement.query([])?;
    let mut pairs = Vec::new();
    while let Some(row) = rows.next()? {
        pairs.push(SprintPair {
            board: row
                .get::<_, i64>(0)?
                .try_into()
                .map_err(|_| Error::Internal)?,
            sprint: row
                .get::<_, i64>(1)?
                .try_into()
                .map_err(|_| Error::Internal)?,
        });
    }
    Ok(pairs)
}

fn numbers(pair: SprintPair) -> Result<(i64, i64), Error> {
    if pair.board == 0 || pair.sprint == 0 {
        return Err(Error::InvalidRequest);
    }
    Ok((
        pair.board.try_into().map_err(|_| Error::InvalidRequest)?,
        pair.sprint.try_into().map_err(|_| Error::InvalidRequest)?,
    ))
}
