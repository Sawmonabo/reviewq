//! Finds the review a ticket key names.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use reviewq_domain::identity::{MergeRequestIid, TicketKey};

use crate::access::AppError;
use crate::queue::ReviewSource;
use crate::workspace::ConfiguredProject;

use super::project_history::since;
use super::{
    ChangeOrder, HistoryCandidate, ProjectHistoryStore, ReviewResolution, ReviewSourceReader,
};

/// As many matches as an ambiguous answer lists, and as many closed merge requests as one
/// lookup reads at a time to confirm them: a ticket that a hundred closed merge requests name
/// is ambiguous long before the last one is read.
const MAX_CANDIDATES: usize = 20;

/// As many pages of changes since the stored history as one lookup reads, newest first.
/// History the queue has not brought up to date in months can have thousands of changes, and
/// reading them all takes longer than a caller waits.
const CHANGED_PAGES: u32 = 3;

/// The ticket's one open merge request in `projects`, or its one closed or merged one when
/// none is open. Several matches come back as their URLs, most recently updated first.
pub(super) async fn resolve(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    projects: Vec<ConfiguredProject>,
    key: TicketKey,
) -> Result<ReviewResolution, AppError> {
    let mut found = Vec::new();
    for project in &projects {
        let open = source
            .ticket_reviews(project.clone(), vec![key.clone()])
            .await
            .map_err(retryable)?;
        found.extend(open.into_iter().map(|matched| matched.review));
    }
    if found.is_empty() {
        for project in projects {
            found.extend(closed(store, source, project, &key).await?);
        }
    }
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

/// The closed and merged merge requests of `project` that name `key`, and no more once
/// [`MAX_CANDIDATES`] are confirmed. Reading every merge request of a large project takes
/// longer than a caller waits, so the queue's stored history answers up to its watermark and
/// GitLab for what changed since. GitLab's own search answers for a project with no valid
/// stored history, and adds to it when more changed than one lookup reads; the search misses
/// a merge request that names the ticket in its branch alone.
async fn closed(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    project: ConfiguredProject,
    key: &TicketKey,
) -> Result<Vec<ReviewSource>, AppError> {
    let Some(known) = store.ticket_history(project.clone(), key.clone()).await? else {
        return source
            .searched_history(project, key.clone(), MAX_CANDIDATES)
            .await
            .map_err(retryable);
    };
    let mut iids: BTreeSet<_> = known.iids.into_iter().collect();
    let mut found = Vec::new();
    if !changed_since(source, &project, key, known.watermark_ms, &mut iids).await? {
        found = source
            .searched_history(project.clone(), key.clone(), MAX_CANDIDATES)
            .await
            .map_err(retryable)?;
        // The search has read these in full, so they need no second read to confirm.
        for review in &found {
            iids.remove(&review.identity.iid());
        }
    }
    // Each candidate is one read at GitLab, so they are confirmed a batch at a time from the
    // newest, and no further once the answer has all it lists.
    let iids: Vec<_> = iids.into_iter().collect();
    for newest in iids.rchunks(MAX_CANDIDATES) {
        if found.len() >= MAX_CANDIDATES {
            break;
        }
        let candidates = newest
            .iter()
            .rev()
            .map(|iid| HistoryCandidate {
                iid: *iid,
                keys: vec![key.clone()],
            })
            .collect();
        let verified = source
            .verify_history_candidates(project.clone(), candidates)
            .await
            .map_err(retryable)?;
        found.extend(verified.into_iter().map(|matched| matched.review));
    }
    Ok(found)
}

/// Adds to `iids` the closed and merged merge requests that changed since `watermark` and
/// name `key`, reading the newest changes first. False when more changed than
/// [`CHANGED_PAGES`] hold, or a page is too large to read, so the read stopped short: then
/// an older change that names the ticket in its branch alone is missed, as the search that
/// fills in reads titles and descriptions only.
async fn changed_since(
    source: &dyn ReviewSourceReader,
    project: &ConfiguredProject,
    key: &TicketKey,
    watermark: i64,
    iids: &mut BTreeSet<MergeRequestIid>,
) -> Result<bool, AppError> {
    for page in 1..=CHANGED_PAGES {
        let changed = match source
            .project_history_page(
                project.clone(),
                page,
                Some(since(watermark)),
                ChangeOrder::NewestFirst,
            )
            .await
        {
            Ok(changed) => changed,
            Err(AppError::PayloadTooLarge) => return Ok(false),
            Err(error) => return Err(retryable(error)),
        };
        iids.extend(
            changed
                .rows
                .into_iter()
                .filter(|row| row.closed && row.keys.contains(key))
                .map(|row| row.iid),
        );
        if !changed.more {
            return Ok(true);
        }
    }
    Ok(false)
}

/// GitLab's lists can move while a lookup reads them: a new merge request shifts a page and
/// one is read twice, or a candidate is reopened between the open and closed passes. Asking
/// again answers, so the lookup reports that rather than a conflict with the caller.
fn retryable(error: AppError) -> AppError {
    match error {
        AppError::Conflict => AppError::Unavailable,
        error => error,
    }
}
