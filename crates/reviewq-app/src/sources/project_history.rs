use reviewq_domain::identity::{MergeRequestIid, TicketKey};

use crate::access::{AppError, AppFuture};
use crate::workspace::ConfiguredProject;

use super::{MatchedReview, RefreshAttempt, ReviewSourceReader};

const HISTORY_PAGES: u32 = 2_000;
const OVERLAP_MS: i64 = 60_000;

/// Where a read of what changed after `watermark` starts: a little before it, so a merge
/// request updated in the moment the last scan ended is read again rather than missed.
pub(super) fn since(watermark: i64) -> i64 {
    watermark.saturating_sub(OVERLAP_MS).max(0)
}

/// Which end of the merge requests changed since a watermark a history read starts from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeOrder {
    /// Oldest change first, as a scan needs to carry its watermark forward page by page.
    OldestFirst,
    /// Newest change first, so a read that stops early has the most recent changes.
    NewestFirst,
}

pub struct ProjectHistoryRow {
    pub iid: MergeRequestIid,
    pub title: String,
    pub branch: String,
    pub updated_at_ms: i64,
    pub closed: bool,
    pub keys: Vec<TicketKey>,
}

pub struct ProjectHistoryPage {
    pub rows: Vec<ProjectHistoryRow>,
    pub more: bool,
}

pub struct HistoryCandidate {
    pub iid: MergeRequestIid,
    pub keys: Vec<TicketKey>,
}

/// What the last finished history scan of one project knows about one ticket.
pub struct TicketHistory {
    /// The newest update that scan had seen.
    pub watermark_ms: i64,
    /// The closed and merged merge requests that named the ticket then.
    pub iids: Vec<MergeRequestIid>,
}

pub trait ProjectHistoryStore: Send + Sync {
    fn begin_project_history(
        &self,
        attempt: RefreshAttempt,
        project: ConfiguredProject,
    ) -> AppFuture<'_, Option<i64>>;
    fn stage_project_history(
        &self,
        attempt: RefreshAttempt,
        project: ConfiguredProject,
        rows: Vec<ProjectHistoryRow>,
    ) -> AppFuture<'_, ()>;
    fn finish_project_history(
        &self,
        attempt: RefreshAttempt,
        project: ConfiguredProject,
        watermark: i64,
    ) -> AppFuture<'_, ()>;
    fn invalidate_project_history(
        &self,
        attempt: RefreshAttempt,
        project: ConfiguredProject,
    ) -> AppFuture<'_, ()>;
    fn project_history_candidates(
        &self,
        attempt: RefreshAttempt,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> AppFuture<'_, Vec<HistoryCandidate>>;

    /// What the last finished scan of `project` knows about `key`, or `None` while the project
    /// has no valid scan. It only reads, so it needs no refresh attempt.
    fn ticket_history(
        &self,
        project: ConfiguredProject,
        key: TicketKey,
    ) -> AppFuture<'_, Option<TicketHistory>>;
}

pub(super) async fn closed_matches(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    attempt: RefreshAttempt,
    project: ConfiguredProject,
    keys: Vec<TicketKey>,
) -> Result<Vec<MatchedReview>, AppError> {
    let watermark = store
        .begin_project_history(attempt, project.clone())
        .await?;
    let result = collect(
        store,
        source,
        attempt,
        &project,
        watermark.map(since),
        watermark.unwrap_or(0),
    )
    .await;
    let next = match result {
        Ok(next) => next,
        Err(AppError::Conflict) if watermark.is_some() => {
            store.invalidate_project_history(attempt, project).await?;
            return Err(AppError::Conflict);
        }
        Err(error) => return Err(error),
    };
    store
        .finish_project_history(attempt, project.clone(), next)
        .await?;
    let candidates = store
        .project_history_candidates(attempt, project.clone(), keys)
        .await?;
    source.verify_history_candidates(project, candidates).await
}

async fn collect(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    attempt: RefreshAttempt,
    project: &ConfiguredProject,
    since: Option<i64>,
    mut watermark: i64,
) -> Result<i64, AppError> {
    let mut previous = since.unwrap_or(i64::MIN);
    for page in 1..=HISTORY_PAGES {
        let observed = source
            .project_history_page(project.clone(), page, since, ChangeOrder::OldestFirst)
            .await?;
        for row in &observed.rows {
            if row.updated_at_ms < previous {
                return Err(AppError::Conflict);
            }
            previous = row.updated_at_ms;
            watermark = watermark.max(previous);
        }
        if !observed.rows.is_empty() {
            store
                .stage_project_history(attempt, project.clone(), observed.rows)
                .await?;
        }
        if !observed.more {
            return Ok(watermark);
        }
    }
    Err(AppError::PayloadTooLarge)
}
