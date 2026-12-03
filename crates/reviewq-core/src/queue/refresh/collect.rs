//! The scoped collection: the boards' issues and sprints, and the merge requests that name them.

use std::collections::{HashMap, HashSet};

use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::{BoardId, ProjectId, SprintId};

use super::{MAX_PUBLICATION_REVIEWS, RefreshAttempt};
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, ScopedSprint, ScopedTicket,
};
use crate::queue::history::HistorySource;
use crate::queue::sprints::LoadedSprint;
use crate::settings::workspace::WorkspaceScope;
use crate::settings::{git_hosting, issue_tracker};
use crate::{Core, Error};

const MAX_PAGES: usize = 2_000;
const MAX_ISSUES: usize = 8_192;
const MAX_ASSOCIATIONS: usize = 16_384;
const MAX_SPRINTS: usize = 512;

pub struct MatchedReview {
    pub review: ReviewSource,
    pub keys: Vec<TicketKey>,
}

pub struct ScopedIssue {
    pub board: BoardId,
    pub ticket: ScopedTicket,
    pub sprint_ids: Vec<SprintId>,
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct ScopedMatch {
    pub board: BoardId,
    pub key: TicketKey,
}

#[derive(Default)]
pub struct SourceObservation {
    pub reviews: HashMap<MrIdentity, (ReviewSource, HashSet<ScopedMatch>)>,
    pub owned: Vec<ReviewSource>,
    pub issues: Vec<ScopedIssue>,
    pub sprints: Vec<ScopedSprint>,
    pub loaded_sprints: Vec<LoadedSprint>,
    pub retired_sprints: Vec<(BoardId, SprintId)>,
}

impl SourceObservation {
    pub(super) fn validation(reviews: Vec<ReviewSource>) -> Self {
        Self {
            reviews: reviews
                .into_iter()
                .map(|review| (review.identity.clone(), (review, HashSet::new())))
                .collect(),
            ..Self::default()
        }
    }
}

/// Produces a complete compact scope before publishing any discovered row.
pub(super) async fn collect(
    core: &Core,
    listing: &dyn ReviewListing,
    tracker: &dyn IssueTrackerConnection,
    scope: &WorkspaceScope,
    projects: Vec<ConfiguredProject>,
    attempt: RefreshAttempt,
) -> Result<SourceObservation, Error> {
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
    let mut observation = SourceObservation::default();
    let mut requirements = HashMap::<&ProjectId, HashMap<TicketKey, Vec<&BoardId>>>::new();
    let mut total_associations = 0;
    let mut total_memberships = 0;
    for board in scope.boards.iter().filter(|board| board.selection.enabled) {
        let board_id = &board.selection.board_id;
        let mut issues = scoped_issues(tracker, board, None)
            .await
            .map_err(by_issue_tracker)?;
        if observation.issues.len() + issues.len() > MAX_ISSUES {
            return Err(Error::PayloadTooLarge);
        }
        for project in scope.projects_for(board) {
            let keys = requirements.entry(project).or_default();
            for key in issues.keys() {
                total_associations += 1;
                if total_associations > MAX_ASSOCIATIONS {
                    return Err(Error::PayloadTooLarge);
                }
                keys.entry(key.clone()).or_default().push(board_id);
            }
        }
        if board.board_type == BoardType::Scrum {
            let sprints = active_sprints(tracker, board_id)
                .await
                .map_err(by_issue_tracker)?;
            if observation.sprints.len() + sprints.len() > MAX_SPRINTS {
                return Err(Error::PayloadTooLarge);
            }
            for sprint in sprints {
                let members = scoped_issues(tracker, board, Some(sprint.id.clone())).await;
                for key in members.map_err(by_issue_tracker)?.keys() {
                    let issue = issues.get_mut(key).ok_or(Error::Conflict)?;
                    total_memberships += 1;
                    if total_memberships > MAX_ASSOCIATIONS {
                        return Err(Error::PayloadTooLarge);
                    }
                    issue.sprint_ids.push(sprint.id.clone());
                }
                observation.sprints.push(sprint);
            }
        }
        observation.issues.extend(issues.into_values());
    }
    // The boards and keys an open merge request matched, the boards borrowed from the scope.
    let mut open = HashMap::<&BoardId, HashSet<TicketKey>>::new();
    let mut matches = 0;
    for project in &projects {
        if let Some(keys) = requirements.get(&project.project_id) {
            if keys.is_empty() {
                continue;
            }
            let listed = crate::queue::history::open_matches(
                history,
                project,
                keys.keys().cloned().collect(),
            )
            .await
            .map_err(by_git_hosting)?;
            for found in listed {
                for key in &found.keys {
                    for board in keys.get(key).into_iter().flatten() {
                        open.entry(*board).or_default().insert(key.clone());
                    }
                }
                let exact = matches_for(&found, keys);
                add_match(&mut observation, found.review, exact, &mut matches)?;
            }
        }
    }
    for project in projects {
        if let Some(mut keys) = requirements.remove(&project.project_id) {
            keys.retain(|key, boards| {
                boards.retain(|board| !open.get(board).is_some_and(|open| open.contains(key)));
                !boards.is_empty()
            });
            // Run with no key left too: that moves the stored history on a little, so lookups
            // find it nearer current, and never holds the refresh back.
            for found in crate::queue::history::closed_matches(
                core,
                history,
                &project,
                keys.keys().cloned().collect(),
                attempt.settings_revision,
            )
            .await
            .map_err(by_git_hosting)?
            {
                let exact = matches_for(&found, &keys);
                add_match(&mut observation, found.review, exact, &mut matches)?;
            }
        }
    }
    if !requirements.is_empty() {
        return Err(Error::Conflict);
    }
    for identity in core.queue().retained_reviews(attempt).await? {
        if !observation.reviews.contains_key(&identity) {
            match listing.review(identity).await {
                Ok(review) => observation.owned.push(review),
                Err(Error::NotFound) => (),
                Err(error) => return Err(by_git_hosting(error)),
            }
        }
    }
    let mut loaded_count = 0;
    for sprint in core.queue().loaded_sprint_catalog(attempt).await? {
        let board = scope.boards.iter().find(|board| {
            board.selection.enabled
                && board.board_type == BoardType::Scrum
                && board.selection.board_id == sprint.board
        });
        let Some(board) = board else {
            observation.retired_sprints.push((sprint.board, sprint.id));
            continue;
        };
        let tickets = if observation
            .sprints
            .iter()
            .any(|current| current.board == sprint.board && current.id == sprint.id)
        {
            observation
                .issues
                .iter()
                .filter(|issue| {
                    issue.board == sprint.board && issue.sprint_ids.contains(&sprint.id)
                })
                .map(|issue| issue.ticket.key.clone())
                .collect::<std::collections::BTreeSet<_>>()
        } else {
            match scoped_issues(tracker, board, Some(sprint.id.clone())).await {
                Ok(issues) => issues.into_keys().collect(),
                Err(Error::NotFound) => {
                    observation.retired_sprints.push((sprint.board, sprint.id));
                    continue;
                }
                Err(error @ Error::StaleRevision) => return Err(error),
                Err(_) => continue,
            }
        };
        loaded_count += tickets.len();
        if loaded_count > MAX_ASSOCIATIONS {
            return Err(Error::PayloadTooLarge);
        }
        observation
            .loaded_sprints
            .push(LoadedSprint { sprint, tickets });
    }
    Ok(observation)
}

pub(crate) async fn scoped_issues(
    tracker: &dyn IssueTrackerConnection,
    board: &BoardScope,
    sprint: Option<SprintId>,
) -> Result<HashMap<TicketKey, ScopedIssue>, Error> {
    let mut issues = HashMap::new();
    let mut seen = HashSet::new();
    let mut next = None;
    for _ in 0..MAX_PAGES {
        let page = tracker
            .issues(board.clone(), sprint.clone(), next, 100)
            .await?;
        if issues.len() + page.items.len() > MAX_ISSUES {
            return Err(Error::PayloadTooLarge);
        }
        for ticket in page.items {
            let key = ticket.key.clone();
            let previous = issues.insert(
                key,
                ScopedIssue {
                    board: board.selection.board_id.clone(),
                    ticket,
                    sprint_ids: Vec::new(),
                },
            );
            if previous.is_some() {
                return Err(Error::Conflict);
            }
        }
        let Some(token) = page.continuation else {
            return Ok(issues);
        };
        if !seen.insert(token.clone()) {
            return Err(Error::Conflict);
        }
        next = Some(token);
    }
    Err(Error::PayloadTooLarge)
}

async fn active_sprints(
    tracker: &dyn IssueTrackerConnection,
    board: &BoardId,
) -> Result<Vec<ScopedSprint>, Error> {
    let mut sprints = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0;
    for _ in 0..MAX_PAGES {
        let page = tracker.sprints(board.clone(), offset, false).await?;
        if sprints.len() + page.items.len() > MAX_SPRINTS {
            return Err(Error::PayloadTooLarge);
        }
        for sprint in page.items {
            if sprint.board != *board || !seen.insert(sprint.id.clone()) {
                return Err(Error::Conflict);
            }
            sprints.push(sprint);
        }
        let Some(next) = page.next else {
            return Ok(sprints);
        };
        if next <= offset {
            return Err(Error::Conflict);
        }
        offset = next;
    }
    Err(Error::PayloadTooLarge)
}

fn matches_for(
    review: &MatchedReview,
    keys: &HashMap<TicketKey, Vec<&BoardId>>,
) -> HashSet<ScopedMatch> {
    let mut selections = HashSet::new();
    for key in &review.keys {
        if let Some(boards) = keys.get(key) {
            selections.extend(boards.iter().map(|board| ScopedMatch {
                board: (*board).clone(),
                key: key.clone(),
            }));
        }
    }
    selections
}

fn add_match(
    observation: &mut SourceObservation,
    review: ReviewSource,
    selections: HashSet<ScopedMatch>,
    matches: &mut usize,
) -> Result<(), Error> {
    if selections.is_empty() {
        return Ok(());
    }
    *matches += selections.len();
    if *matches > MAX_ASSOCIATIONS || observation.reviews.len() >= MAX_PUBLICATION_REVIEWS {
        return Err(Error::PayloadTooLarge);
    }
    if observation
        .reviews
        .insert(review.identity.clone(), (review, selections))
        .is_some()
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
