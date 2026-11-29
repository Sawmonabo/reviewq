//! Finds the review a ticket key names.

use std::cmp::Reverse;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use tokio::time::timeout;

use reviewq_domain::identity::TicketKey;

use crate::access::AppError;
use crate::queue::{MergeRequestState, ReviewSource};
use crate::workspace::ConfiguredProject;

use super::project_history::{HISTORY_PAGES, catch_up, open_matches};
use super::{ProjectHistoryStore, ReviewResolution, ReviewSourceReader};

/// As many matches as an ambiguous answer lists, and as many closed merge requests as one
/// lookup reads at a time to confirm them: a ticket that a hundred closed merge requests name
/// is ambiguous long before the last one is read.
const MAX_CANDIDATES: usize = 20;

/// How long one lookup reads before it answers that it is not done. It is shorter than the
/// 30 seconds a model's `get_review` call gets, so ReviewQ answers in its own words. History
/// read until then is saved, so asking again goes on from there; the open pass before it saves
/// nothing, so a lookup still in it when the time is up says so instead.
const LOOKUP_TIME: Duration = Duration::from_secs(20);

/// As many projects as the open pass reads at once: as many as GitLab requests ReviewQ sends at
/// a time, so the requests are always busy while a project's pass reads one thing, and more
/// would only wait for them.
const OPEN_PASSES: usize = 4;

/// The ticket's one open merge request in `projects`, or its one closed or merged one when
/// none is open. Several matches come back as their URLs, most recently updated first.
pub(super) async fn resolve(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    projects: Vec<ConfiguredProject>,
    key: TicketKey,
) -> Result<ReviewResolution, AppError> {
    let opened = AtomicBool::new(false);
    let mut found = match timeout(LOOKUP_TIME, find(store, source, projects, &key, &opened)).await {
        Ok(found) => found.map_err(retryable)?,
        Err(_) if opened.load(Ordering::Relaxed) => return Err(AppError::Unfinished),
        Err(_) => return Err(AppError::LookupTooSlow),
    };
    // IIDs order the merge requests of one project only, so the answer orders by last update.
    found.sort_by_key(|review| Reverse(review.updated_at_ms));
    if found.len() == 1 {
        return found
            .pop()
            .map(ReviewResolution::Found)
            .ok_or(AppError::NotFound);
    }
    if found.is_empty() {
        return Err(AppError::NotFound);
    }
    found
        .iter()
        .take(MAX_CANDIDATES)
        .map(ReviewSource::web_url)
        .collect::<Result<_, _>>()
        .map(ReviewResolution::Ambiguous)
}

/// The open merge requests that name `key`, or else the closed and merged ones. The open pass
/// needs no stored history, so an open match answers at once; it reads the projects a few at
/// a time and answers in their order. `opened` is set once it is done. GitLab's own search
/// reads titles and descriptions only, so the closed ones come from the history the queue
/// refresh stores, brought up to date first: a merge request that names the ticket in its
/// source branch alone is found too.
async fn find(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    projects: Vec<ConfiguredProject>,
    key: &TicketKey,
    opened: &AtomicBool,
) -> Result<Vec<ReviewSource>, AppError> {
    // Built first and only then polled a few at a time: for a stream that builds them in a
    // closure, the compiler cannot prove the lookup's future may move between threads, as
    // the server needs. One not yet started holds only its arguments.
    let passes: Vec<_> = projects
        .iter()
        .map(|project| open_matches(source, project, vec![key.clone()]))
        .collect();
    let passes: Vec<_> = stream::iter(passes).buffered(OPEN_PASSES).collect().await;
    let mut open = Vec::new();
    for pass in passes {
        open.extend(pass?.into_iter().map(|found| found.review));
    }
    opened.store(true, Ordering::Relaxed);
    if !open.is_empty() {
        return Ok(open);
    }
    let mut found = Vec::new();
    let mut stored = Vec::new();
    for (index, project) in projects.iter().enumerate() {
        let caught = catch_up(
            store,
            source,
            project,
            None,
            slice::from_ref(key),
            HISTORY_PAGES,
        )
        .await?;
        let candidates = store
            .project_history_candidates(project.clone(), vec![key.clone()])
            .await?
            // Cleared since this lookup brought it up to date; asking again rebuilds it.
            .ok_or(AppError::Unfinished)?;
        stored.extend(
            candidates
                .into_iter()
                .filter(|candidate| {
                    caught
                        .iter()
                        .all(|known| known.review.identity.iid() != candidate.iid)
                })
                .map(|candidate| (index, candidate)),
        );
        found.extend(caught.into_iter().map(|found| found.review));
    }
    // Each candidate is one read at GitLab, so they are confirmed a batch at a time from the
    // newest in every project, and no further once the answer has all it lists.
    stored.sort_by_key(|(_, candidate)| Reverse(candidate.updated_at_ms));
    for batch in stored.chunks(MAX_CANDIDATES) {
        if found.len() >= MAX_CANDIDATES {
            break;
        }
        for (index, project) in projects.iter().enumerate() {
            let mine: Vec<_> = batch
                .iter()
                .filter(|(of, _)| *of == index)
                .map(|(_, candidate)| candidate.clone())
                .collect();
            if mine.is_empty() {
                continue;
            }
            let verified = source
                .verify_history_candidates(project.clone(), mine)
                .await?;
            found.extend(verified.into_iter().map(|matched| matched.review));
        }
    }
    // One reopened since the open pass ran is open now, and an open match is the answer.
    if found
        .iter()
        .any(|review| review.state == MergeRequestState::Open)
    {
        found.retain(|review| review.state == MergeRequestState::Open);
    }
    Ok(found)
}

/// GitLab's list can move while a lookup reads it, and the stored history can be cleared while
/// a lookup saves to it. Asking again answers, so the lookup reports that it has not finished
/// rather than a conflict with the caller.
fn retryable(error: AppError) -> AppError {
    match error {
        AppError::Conflict => AppError::Unfinished,
        error => error,
    }
}

#[cfg(test)]
mod tests;
