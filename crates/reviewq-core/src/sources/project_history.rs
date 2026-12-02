use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_utils::text::with_full_stop;

use super::MatchedReview;
use crate::Error;
use crate::access::GITLAB;
use crate::error::ProblemKind;
use crate::providers::git_hosting::provider::{
    HistoryCandidate, ProjectHistoryPage, ProjectHistoryRow, ReviewListing,
};
use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::providers::git_hosting::update_seek::UpdateSeek;

/// As many pages as one read of what changed takes. Each page of a saved scan is saved as it
/// is read, so a project with more changes than this is brought up to date by the scans after.
pub(super) const HISTORY_PAGES: u32 = 2_000;

/// As many pages as a refresh reads of a project's history when none of its tickets needs it,
/// so keeping the history current never holds the queue back.
const SPARE_PAGES: u32 = 20;

/// How long a change GitLab stamped may take to show in its lists: GitLab stamps an update when
/// it begins to save it, so a list read in that time may not hold it yet.
const OVERLAP_MS: i64 = 60_000;

/// The overlap of the open pass's read of what changed when GitLab's answer had no `Date`, and
/// ReviewQ's own clock, which may be off from GitLab's, stands in for it.
const LOCAL_OVERLAP_MS: i64 = 10 * 60_000;

/// Where the stored history of one project stood when a scan of it began.
#[derive(Clone, Copy, Debug)]
pub struct HistoryStart {
    /// The settings the scan saves under: a page read under other settings is refused.
    pub settings: Revision,
    /// The history holds the newest state of every merge request last updated before this
    /// time. `None` while it holds no valid history.
    pub watermark: Option<i64>,
    /// Where the last scan stopped before it read to the end, when it did: the next scan goes
    /// on from there. `None` after a scan that read to the end.
    pub resume: Option<i64>,
}

/// One page of a scan to save.
pub struct HistoryPage {
    pub settings: Revision,
    /// Where the scan began, or `None` for a scan from the oldest update. Only a scan that began
    /// within the stored history moves its watermark.
    pub from: Option<i64>,
    pub rows: Vec<ProjectHistoryRow>,
    /// The watermark the scan reaches with this page.
    pub watermark: i64,
    /// Where the scan stops if it stops after this page, or `None` once it has read to the end.
    pub resume: Option<i64>,
}

/// The stored history of closed and merged merge requests that ticket lookups and the queue
/// refresh share. Every scan saves page by page, so two scans of one project at once, or one
/// cut off by its caller's deadline, never undo each other's pages.
pub trait ProjectHistoryStore: Send + Sync {
    /// Where `project`'s stored history stands. It only reads.
    fn project_history_start(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<HistoryStart, Error>>;

    /// Saves one page and where the scan would resume in one write, and makes no write when the
    /// page changes nothing stored. The watermark moves forward to the page's only when the
    /// scan began within the stored history, so what both scans read joins up. A closed row
    /// from before the stored watermark that the history does not hold was superseded by a
    /// newer read, so it stays out. `StaleRevision` when the settings changed or `project` is no
    /// longer configured, and `Conflict` for a page read from a time while the stored history
    /// is not valid: it was cleared since, and a scan from the start must rebuild it.
    fn save_project_history(
        &self,
        project: ConfiguredProject,
        page: HistoryPage,
    ) -> BoxFuture<'_, Result<(), Error>>;

    /// The closed and merged merge requests the stored history of `project` holds that name
    /// one of `keys`, in IID order, or `None` while it holds no valid history. It only reads.
    fn project_history_candidates(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<Option<Vec<HistoryCandidate>>, Error>>;
}

/// The open merge requests of `project` that name one of `keys`, for a ticket lookup and the
/// queue refresh alike. It needs no stored history. GitLab lists a merge request it is merging
/// apart from the open ones, and records the move between the two lists as an update, so one
/// that moved between the reads of the two lists, and is in neither, is among what changed
/// since the first read began. Those changes are read once, unsaved, and an open merge
/// request among them that names a key but was not listed is read again and included. More
/// changes than [`HISTORY_PAGES`] hold in that time are `PayloadTooLarge`.
pub(super) async fn open_matches(
    source: &dyn ReviewListing,
    project: &ConfiguredProject,
    keys: Vec<TicketKey>,
) -> Result<Vec<MatchedReview>, Error> {
    let watch: HashSet<_> = keys.iter().cloned().collect();
    let listing = source.ticket_reviews(project.clone(), keys).await?;
    let mut open = listing.reviews;
    let since = match listing.listed_at_ms {
        Some(listed_at) => listed_at.saturating_sub(OVERLAP_MS),
        None => local_now_ms()?.saturating_sub(LOCAL_OVERLAP_MS),
    };
    let mut changes = Changes::new(&watch);
    let mut seek = UpdateSeek::new(Some(since));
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
    Err(Error::PayloadTooLarge)
}

/// ReviewQ's own clock, which stands in for GitLab's when its answer has no `Date`. That is
/// written to the service log once.
fn local_now_ms() -> Result<i64, Error> {
    static TOLD: AtomicBool = AtomicBool::new(false);
    if !TOLD.swap(true, Ordering::Relaxed) {
        eprintln!(
            "GitLab answered without a Date header, so ticket lookups read the open merge \
             requests' changes from ten minutes before ReviewQ's own clock."
        );
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Internal)?;
    i64::try_from(now.as_millis()).map_err(|_| Error::Internal)
}

/// The refresh's closed pass for the `keys` its open pass matched none of: the merge requests
/// of `project` that name one of them, from its stored history brought up to date first by
/// [`catch_up`]. One found open there is open now too, and is answered as it is. With no key
/// left the answer needs no history, so the refresh only moves it on by [`SPARE_PAGES`] and
/// publishes whatever that read does: one that stops short is progress, and any other failure
/// there is written to the service log.
pub(super) async fn closed_matches(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewListing,
    project: &ConfiguredProject,
    keys: Vec<TicketKey>,
    settings: Revision,
) -> Result<Vec<MatchedReview>, Error> {
    if keys.is_empty() {
        let read = catch_up(
            store,
            source,
            project,
            Some(settings),
            &[],
            SPARE_PAGES,
            &AtomicBool::new(false),
        )
        .await;
        if let Err(error) = read
            && error.kind() != Some(ProblemKind::Unfinished)
        {
            eprintln!(
                "The refresh left the history of GitLab project {} as it stood. {}",
                project.project_id.get(),
                with_full_stop(&error.to_string())
            );
        }
        return Ok(Vec::new());
    }
    let mut found = catch_up(
        store,
        source,
        project,
        Some(settings),
        &keys,
        HISTORY_PAGES,
        &AtomicBool::new(false),
    )
    .await?;
    let candidates = store
        .project_history_candidates(project.clone(), keys)
        .await?
        .ok_or(Error::StaleRevision)?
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
/// as it is read. `settings`, when given, is the settings revision the caller read its
/// projects under.
///
/// The stored watermark keeps one promise: the history holds the newest state of every merge
/// request last updated before it. GitLab stamps an update when it begins to save it, so a
/// list may not yet hold one stamped up to [`OVERLAP_MS`] before GitLab's clock when it made
/// the list. A scan therefore counts as seen only what is before where its next read starts
/// and also more than that long before an update an answer held that came back before every
/// page counted was asked for: GitLab made each of those pages at a clock past that update,
/// so each holds every row of its part of the list stamped that long before it. That rests on
/// the order of the requests alone, not on any clock. A scan of one page counts on its own
/// newest update, as GitLab made the page after it. A scan whose first page has more after it
/// reads the project's newest update, and then reads again from its start, so the count is
/// held back neither by GitLab's clock nor to a minute behind where it stopped; that first
/// page is read twice. A scan that stopped before the end resumes where it stopped, without
/// the overlap, but only a scan that began within the stored history moves the watermark, so
/// the next scan after one that read to the end reads the overlap again.
///
/// It runs before a closed pass for `keys`, which no merge request the open pass listed names,
/// and answers the merge requests the scan read open naming one of them, in their current
/// state. One still open was reopened after the open pass ran, which the closed pass would miss
/// as the history no longer holds it as closed. One closed since the scan read it is not in the
/// history yet. It is `Unfinished` once it has read `pages`: what it read is saved, so the next
/// scan goes on from there. It sets `saved` once it has saved a page with more after it, from
/// where a scan cut short there goes on.
pub(super) async fn catch_up(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewListing,
    project: &ConfiguredProject,
    settings: Option<Revision>,
    keys: &[TicketKey],
    pages: u32,
    saved: &AtomicBool,
) -> Result<Vec<MatchedReview>, Error> {
    let start = store.project_history_start(project.clone()).await?;
    if settings.is_some_and(|settings| settings != start.settings) {
        return Err(Error::StaleRevision);
    }
    let from = start.watermark.map(|watermark| {
        start
            .resume
            .map_or(watermark, |resume| resume.max(watermark))
    });
    let watch: HashSet<_> = keys.iter().cloned().collect();
    let mut changes = Changes::new(&watch);
    let mut seek = UpdateSeek::new(from);
    // The newest update of the project and of the first page, once read, which came back
    // before every page read since was asked for; until then a page counts on itself only.
    let mut bound = None::<Option<i64>>;
    for _ in 0..pages {
        let observed = changes.read(source, project, &mut seek).await?;
        let own = observed.rows.iter().map(|row| row.updated_at_ms).max();
        // The first page of several is read again once the project's newest update is known,
        // and not saved: saved, where it ends would be stored as where the next scan resumes
        // while the watermark stays behind it, should this scan stop before its next save.
        if bound.is_none() && observed.more {
            bound = Some(own.max(source.project_latest_update(project.clone()).await?));
            seek = seek.restart(from);
            continue;
        }
        let watermark = match bound.unwrap_or(own) {
            Some(newest) => {
                let seen = newest.saturating_sub(OVERLAP_MS);
                seek.since().map_or(seen, |since| since.min(seen))
            }
            // An empty page counts nothing new as seen.
            None => from.unwrap_or(0),
        };
        let resume = if observed.more { seek.since() } else { None };
        let page = HistoryPage {
            settings: start.settings,
            from,
            rows: observed.rows,
            watermark,
            resume,
        };
        store.save_project_history(project.clone(), page).await?;
        if !observed.more {
            return changes.verify(source, project).await;
        }
        // Still counting through the moment the scan began at, it has saved nothing a scan
        // after it would start further on from.
        if resume > from {
            saved.store(true, Ordering::Relaxed);
        }
    }
    Err(Error::Provider(
        GITLAB.problem(ProblemKind::Unfinished, None),
    ))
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
        source: &dyn ReviewListing,
        project: &ConfiguredProject,
        seek: &mut UpdateSeek,
    ) -> Result<ProjectHistoryPage, Error> {
        let observed = source.project_history_page(project.clone(), *seek).await?;
        *seek = observed.next;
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
        source: &dyn ReviewListing,
        project: &ConfiguredProject,
    ) -> Result<Vec<MatchedReview>, Error> {
        if self.open.is_empty() {
            return Ok(Vec::new());
        }
        source
            .verify_history_candidates(project.clone(), self.open.into_values().collect())
            .await
    }
}
