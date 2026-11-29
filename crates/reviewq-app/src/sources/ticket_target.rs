//! Finds the review a ticket key names.

use std::collections::BTreeSet;

use reviewq_domain::identity::TicketKey;

use crate::access::AppError;
use crate::queue::ReviewSource;
use crate::workspace::ConfiguredProject;

use super::project_history::{HISTORY_PAGES, OVERLAP_MS};
use super::{HistoryCandidate, ProjectHistoryStore, ReviewResolution, ReviewSourceReader};

/// As many matches as an ambiguous answer lists, and as many closed merge requests as one
/// lookup reads at a time to confirm them: a ticket that a hundred closed merge requests name
/// is ambiguous long before the last one is read.
const MAX_CANDIDATES: usize = 20;

/// The ticket's one open merge request in `projects`, or its one closed or merged one when
/// none is open. Several matches come back as their URLs.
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
            .await?;
        found.extend(open.into_iter().map(|matched| matched.review));
    }
    if found.is_empty() {
        for project in projects {
            let room = MAX_CANDIDATES.saturating_sub(found.len());
            if room == 0 {
                break;
            }
            found.extend(closed(store, source, project, &key, room).await?);
        }
    }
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

/// The closed and merged merge requests of `project` that name `key`, newest first, and no
/// more once `room` are confirmed. Reading every merge
/// request of a large project takes longer than a caller waits, so the queue's stored history
/// answers up to its watermark and GitLab for what changed since. A project the queue has not
/// scanned yet has no stored history: GitLab's search answers for it, and misses a merge
/// request that names the ticket in its branch alone.
async fn closed(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    project: ConfiguredProject,
    key: &TicketKey,
    room: usize,
) -> Result<Vec<ReviewSource>, AppError> {
    let Some(known) = store.ticket_history(project.clone(), key.clone()).await? else {
        return source.searched_history(project, key.clone()).await;
    };
    let mut iids: BTreeSet<_> = known.iids.into_iter().collect();
    let since = known.watermark_ms.saturating_sub(OVERLAP_MS).max(0);
    let mut page = 1;
    loop {
        let changed = source
            .project_history_page(project.clone(), page, Some(since))
            .await?;
        iids.extend(
            changed
                .rows
                .into_iter()
                .filter(|row| row.closed && row.keys.contains(key))
                .map(|row| row.iid),
        );
        if !changed.more {
            break;
        }
        if page == HISTORY_PAGES {
            return Err(AppError::PayloadTooLarge);
        }
        page += 1;
    }
    // Each candidate is one read at GitLab, so they are confirmed a batch at a time from the
    // newest, and no further once the answer has all it lists.
    let iids: Vec<_> = iids.into_iter().collect();
    let mut found = Vec::new();
    for newest in iids.rchunks(MAX_CANDIDATES) {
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
            .await?;
        found.extend(verified.into_iter().map(|matched| matched.review));
        if found.len() >= room {
            break;
        }
    }
    Ok(found)
}
