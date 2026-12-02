use std::collections::{BTreeMap, BTreeSet};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::numbers::Revision;

use super::SprintPair;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::issue_trackers::provider::{IssueTrackerConnection, ScopedSprint};
use crate::settings::workspace::WorkspaceScope;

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

pub async fn collect_sprint_pairs(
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
                let keys = crate::sources::scoped_issues(source, binding, Some(sprint.id))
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
