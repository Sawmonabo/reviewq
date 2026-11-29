use std::collections::{BTreeMap, HashSet};

use reviewq_domain::identity::{MergeRequestIid, Revision, TicketKey};

use crate::access::{AppError, AppFuture};
use crate::queue::MergeRequestState;
use crate::workspace::ConfiguredProject;

use super::{MatchedReview, ReviewSourceReader};

/// As many pages as one read of what changed takes. Each page of a saved scan is saved as it
/// is read, so a project with more changes than this is brought up to date by the scans after.
const HISTORY_PAGES: u32 = 2_000;

/// How long a change GitLab stamped may take to show in its lists: GitLab stamps an update when
/// it begins to save it, so a list read in that time may not hold it yet. A read counts as seen
/// only what changed this long before GitLab's own clock at its start, so local clock skew does
/// not matter.
const OVERLAP_MS: i64 = 60_000;

/// Where the next read of a merge request list starts, when GitLab lists it oldest update
/// first from a time. Each read asks for the rows from just before the newest update the last
/// read held, not for the next page number: a merge request updated or closed mid-read leaves
/// its place in the list, and with page numbers the row after it would slide onto a page
/// already read and be skipped. Only rows of one moment, more than a page holds, are passed
/// over by count, as no later start would read past them.
#[derive(Clone, Copy, Debug)]
pub struct UpdateSeek {
    since: Option<i64>,
    skip: u32,
}

impl UpdateSeek {
    /// A read from `since`, or from the oldest update.
    pub fn new(since: Option<i64>) -> Self {
        Self { since, skip: 0 }
    }

    /// The time the next read starts from, inclusive.
    pub fn since(&self) -> Option<i64> {
        self.since
    }

    /// How many rows of the list from [`Self::since`] are already read.
    pub fn skip(&self) -> u32 {
        self.skip
    }

    /// Moves on past rows read from here, given their update times in list order. Rows out of
    /// order, or with one from before where they were asked to start, are not the list that was
    /// asked for: `Conflict`.
    pub fn advance(&mut self, updated: impl IntoIterator<Item = i64>) -> Result<(), AppError> {
        let mut newest = None;
        let mut read = 0_u32;
        for at in updated {
            if at < newest.or(self.since).unwrap_or(i64::MIN) {
                return Err(AppError::Conflict);
            }
            newest = Some(at);
            read = read.saturating_add(1);
        }
        // A millisecond before, so a row GitLab shows rounded up is read again, not skipped.
        match newest.map(|at| at.saturating_sub(1)) {
            Some(next) if self.since.is_none_or(|since| next > since) => {
                self.since = Some(next);
                self.skip = 0;
            }
            _ => self.skip = self.skip.saturating_add(read),
        }
        Ok(())
    }
}

pub struct ProjectHistoryRow {
    pub iid: MergeRequestIid,
    pub title: String,
    pub branch: String,
    pub updated_at_ms: i64,
    pub closed: bool,
    /// The tickets the title or source branch names, for an open merge request too.
    pub keys: Vec<TicketKey>,
}

pub struct ProjectHistoryPage {
    pub rows: Vec<ProjectHistoryRow>,
    pub more: bool,
    /// GitLab's own clock when it answered, from the answer's `Date` header.
    pub read_at_ms: i64,
}

/// What a ticket's open pass read: the open merge requests that name one of its tickets, and
/// GitLab's clock when it answered the first read of its lists.
pub struct OpenListing {
    pub reviews: Vec<MatchedReview>,
    pub listed_at_ms: i64,
}

#[derive(Clone)]
pub struct HistoryCandidate {
    pub iid: MergeRequestIid,
    pub keys: Vec<TicketKey>,
    /// Its update as last read, which orders a lookup's reads newest first.
    pub updated_at_ms: i64,
}

/// Where the stored history of one project stood when a scan of it began.
#[derive(Clone, Copy, Debug)]
pub struct HistoryStart {
    /// The settings the scan saves under: a page read under other settings is refused.
    pub settings: Revision,
    /// The history holds every change updated before this time, as last read: the next scan
    /// starts here. `None` while it holds no valid history.
    pub watermark: Option<i64>,
}

/// One page of a scan to save.
pub struct HistoryPage {
    pub settings: Revision,
    /// The watermark the scan's earlier pages reached, which the stored history must reach for
    /// this page to extend it, or `None` for a scan from the oldest update.
    pub from: Option<i64>,
    pub rows: Vec<ProjectHistoryRow>,
    /// The watermark the scan reaches with this page: the stored one moves forward to it.
    pub watermark: i64,
}

/// The stored history of closed and merged merge requests that ticket lookups and the queue
/// refresh share. Every scan saves page by page, so two scans of one project at once, or one
/// cut off by its caller's deadline, never undo each other's pages.
pub trait ProjectHistoryStore: Send + Sync {
    /// Where `project`'s stored history stands. It only reads.
    fn project_history_start(&self, project: ConfiguredProject) -> AppFuture<'_, HistoryStart>;

    /// Saves one page in one write and moves the history's watermark forward, and makes no
    /// write when the page holds nothing the history lacks. A closed row from before the stored
    /// watermark that the history does not hold was superseded by a newer read, so it stays
    /// out. `StaleRevision` when the settings changed or `project` is no longer configured, and
    /// `Conflict` when the stored history no longer reaches the page's `from`: it was cleared
    /// since, and a scan from the start must rebuild it.
    fn save_project_history(
        &self,
        project: ConfiguredProject,
        page: HistoryPage,
    ) -> AppFuture<'_, ()>;

    /// The closed and merged merge requests the stored history of `project` holds that name
    /// one of `keys`, in IID order, or `None` while it holds no valid history. It only reads.
    fn project_history_candidates(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> AppFuture<'_, Option<Vec<HistoryCandidate>>>;
}

/// The open merge requests of `project` that name one of `keys`, for a ticket lookup and the
/// queue refresh alike. It needs no stored history. GitLab lists a merge request it is merging
/// apart from the open ones, and records the move between the two lists as an update, so one
/// that moved between the reads of the two lists, and is in neither, is among what changed
/// since the first read began. Those changes are read once, unsaved, and an open merge
/// request among them that names a key but was not listed is read again and included. More
/// changes than [`HISTORY_PAGES`] hold in that minute are `PayloadTooLarge`.
pub(super) async fn open_matches(
    source: &dyn ReviewSourceReader,
    project: &ConfiguredProject,
    keys: Vec<TicketKey>,
) -> Result<Vec<MatchedReview>, AppError> {
    let watch: HashSet<_> = keys.iter().cloned().collect();
    let listing = source.ticket_reviews(project.clone(), keys).await?;
    let mut open = listing.reviews;
    let mut changes = Changes::new(&watch);
    let mut seek = UpdateSeek::new(Some(listing.listed_at_ms.saturating_sub(OVERLAP_MS)));
    for _ in 0..HISTORY_PAGES {
        if !changes.read(source, project, &mut seek).await?.more {
            for listed in &open {
                changes.open.remove(&listed.review.identity.iid());
            }
            // One closed since is not open now; the saved scan before the closed pass holds it.
            open.extend(
                changes
                    .verify(source, project)
                    .await?
                    .into_iter()
                    .filter(|found| found.review.state == MergeRequestState::Open),
            );
            return Ok(open);
        }
    }
    // Nothing of this read is kept, so asking again would read as much: past the limit.
    Err(AppError::PayloadTooLarge)
}

/// The refresh's closed pass for the `keys` its open pass matched none of: the merge requests
/// of `project` that name one of them, from its stored history brought up to date first by
/// [`catch_up`]. One found open there is open now too, and is answered as it is.
pub(super) async fn closed_matches(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    project: &ConfiguredProject,
    keys: Vec<TicketKey>,
    settings: Revision,
) -> Result<Vec<MatchedReview>, AppError> {
    let mut found = catch_up(store, source, project, Some(settings), &keys).await?;
    if keys.is_empty() {
        return Ok(found);
    }
    let candidates = store
        .project_history_candidates(project.clone(), keys)
        .await?
        .ok_or(AppError::StaleRevision)?
        .into_iter()
        .filter(|candidate| {
            found
                .iter()
                .all(|known| known.review.identity.iid() != candidate.iid)
        })
        .collect();
    found.extend(
        source
            .verify_history_candidates(project.clone(), candidates)
            .await?,
    );
    Ok(found)
}

/// Brings the stored history of `project` up to date, oldest change first, and saves each page
/// as it is read. A scan goes on from where the last one stopped. What a page reads within
/// [`OVERLAP_MS`] of GitLab's clock at the scan's first read is not yet counted as seen, so the
/// next scan reads it again. `settings`, when given, is the settings revision the caller read
/// its projects under.
///
/// It runs before a closed pass for `keys`, which no merge request the open pass listed names,
/// and answers the merge requests the scan read open naming one of them, in their current
/// state. One still open was reopened after the open pass ran, which the closed pass would miss
/// as the history no longer holds it as closed. One closed since the scan read it is not in the
/// history yet. It is `Unfinished` once it has read [`HISTORY_PAGES`]: what it read is saved,
/// so the next scan goes on from there.
pub(super) async fn catch_up(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    project: &ConfiguredProject,
    settings: Option<Revision>,
    keys: &[TicketKey],
) -> Result<Vec<MatchedReview>, AppError> {
    let start = store.project_history_start(project.clone()).await?;
    if settings.is_some_and(|settings| settings != start.settings) {
        return Err(AppError::StaleRevision);
    }
    let watch: HashSet<_> = keys.iter().cloned().collect();
    let mut changes = Changes::new(&watch);
    let mut seek = UpdateSeek::new(start.watermark);
    let mut reached = start.watermark;
    let mut first_read = None;
    for _ in 0..HISTORY_PAGES {
        let observed = changes.read(source, project, &mut seek).await?;
        let seen = first_read
            .get_or_insert(observed.read_at_ms)
            .saturating_sub(OVERLAP_MS);
        // Seen: what changed before where the next read starts and more than a minute before the
        // scan's first read. A project with no merge request at all has nothing to read again.
        let next = seek.since().map_or(0, |since| since.min(seen));
        let page = HistoryPage {
            settings: start.settings,
            from: reached,
            rows: observed.rows,
            watermark: reached.map_or(next, |reached| reached.max(next)),
        };
        reached = Some(page.watermark);
        store.save_project_history(project.clone(), page).await?;
        if !observed.more {
            return changes.verify(source, project).await;
        }
    }
    Err(AppError::Unfinished)
}

/// What a read of a project's changes found of the watched tickets: the open merge requests
/// that name one of them, as each was read last.
struct Changes<'a> {
    watch: &'a HashSet<TicketKey>,
    open: BTreeMap<MergeRequestIid, HistoryCandidate>,
}

impl<'a> Changes<'a> {
    fn new(watch: &'a HashSet<TicketKey>) -> Self {
        Self {
            watch,
            open: BTreeMap::new(),
        }
    }

    /// Reads the page `seek` points at, moves it on, and notes the watched open rows.
    async fn read(
        &mut self,
        source: &dyn ReviewSourceReader,
        project: &ConfiguredProject,
        seek: &mut UpdateSeek,
    ) -> Result<ProjectHistoryPage, AppError> {
        let observed = source.project_history_page(project.clone(), *seek).await?;
        seek.advance(observed.rows.iter().map(|row| row.updated_at_ms))?;
        for row in &observed.rows {
            let named: Vec<_> = row
                .keys
                .iter()
                .filter(|key| !row.closed && self.watch.contains(*key))
                .cloned()
                .collect();
            // A merge request read again later is as that later row says.
            if named.is_empty() {
                self.open.remove(&row.iid);
            } else {
                self.open.insert(
                    row.iid,
                    HistoryCandidate {
                        iid: row.iid,
                        keys: named,
                        updated_at_ms: row.updated_at_ms,
                    },
                );
            }
        }
        Ok(observed)
    }

    /// The noted merge requests in their current state that still name a watched ticket.
    async fn verify(
        self,
        source: &dyn ReviewSourceReader,
        project: &ConfiguredProject,
    ) -> Result<Vec<MatchedReview>, AppError> {
        if self.open.is_empty() {
            return Ok(Vec::new());
        }
        source
            .verify_history_candidates(project.clone(), self.open.into_values().collect())
            .await
    }
}

#[cfg(test)]
mod tests;
