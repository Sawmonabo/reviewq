//! The review queue: the merge requests a refresh found or the reviewer tracks, what each
//! needs, and the pages that list them.

use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReviewId, RunId};
use reviewq_store::Schema;
use rusqlite::Connection;

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::settings;
use crate::{Core, Error};

pub use archive::{
    ArchiveBoard, ArchiveDate, ArchiveFilter, ArchiveItem, ArchiveMembership, ArchiveMetadata,
    ArchivePage, ArchivePosition, ArchiveScope, ArchiveStore, ArchiveTarget,
};
pub use history::{HistoryPage, HistoryStart, ProjectHistoryStore};
pub use list::{
    CompactTicket, Context, FocusedLaunch, QueueFacet, QueueFacets, QueueFilter, QueueItem,
    QueueListItem, QueueOrder, QueueOwnership, QueuePage, QueuePhase, QueuePosition, QueueSortKey,
    ReviewSignals, SprintFilter, SprintPair, UnmatchedTicket, project_review, provider,
};
pub use lookup::{ReviewLookup, SelectedLead};
pub use management::{FindingMatch, ManagementFilter, ManagementReviews, ManagementRuns};
pub use overview::{
    DiscussionCounts, ReviewOverview, RunDetail, RunPosition, RunSummary, SessionPosition,
    SessionSummary,
};
pub use refresh::{
    MAX_PUBLICATION_REVIEWS, MatchedReview, RefreshAdmission, RefreshAttempt, RefreshReceipt,
    ScopedIssue, ScopedMatch, SourceFailure, SourceObservation, SourceRefreshStore, SourceSync,
    queue_sync, refresh_queue,
};
pub use runs::{RunCard, RunCards, RunCardsFilter, RunCardsPosition, StageCounts, WorkspaceQueue};
pub use sprints::{LoadedSprint, SprintStore};
pub use tickets::{TicketQuery, TicketReply};
pub use tracking::{TicketAuthority, TrackReview, TrackedReviewReceipt, TrackingStore};

pub(crate) use discussions::record_discussions;
pub(crate) use overview::lead_for_run;
pub(crate) use reviews::{
    ReadScope, allow_review, check_observation, configured, identity, save_observations,
    save_review, scope, source,
};
pub(crate) use signals::{count_discussions, observe_signals, observe_source};

mod archive;
mod discussions;
mod focus;
mod history;
mod list;
mod lookup;
mod management;
mod overview;
mod projection;
mod refresh;
pub mod resolve;
mod reviews;
mod runs;
mod signals;
mod sprints;
mod stage;
mod tickets;
mod tracking;

/// The queue's tables, the views of what each review needs, and its refresh attempts. Read by
/// other features: see the opening comment of `tables.sql`.
pub(crate) const SCHEMA: Schema = Schema::new("queue", &[include_str!("queue/tables.sql")]);

/// Maximum rows in one compact queue, overview, or run-detail read.
pub const MAX_QUEUE_PAGE: u16 = 100;
/// How long a read waits for the archive's cache or a sprint load before answering busy.
const LOCK_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageContext {
    pub generation: Revision,
    pub authority: [u8; 32],
    pub limit: u16,
    pub projection: Option<i64>,
}

pub struct QueueReadiness {
    pub settings: Revision,
    pub projects: usize,
    pub total_mrs: u64,
    pub sync: SourceSync,
}

/// What the queue does for a caller: the routes' bodies, over the running core.
pub struct Queue<'a> {
    core: &'a Core,
}

impl Core {
    pub fn queue(&self) -> Queue<'_> {
        Queue { core: self }
    }
}

/// The memory the queue keeps between calls: the archive's membership cache and the lock that
/// lets one sprint load run at a time.
#[derive(Default)]
pub(crate) struct State {
    archive: archive::ArchiveCache,
    sprint_load: tokio::sync::Mutex<()>,
}

pub trait QueueStore: Send + Sync {
    fn queue_readiness(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<QueueReadiness>, Error>>;
    fn read_queue(
        &self,
        actor: Actor,
        filter: QueueFilter,
        after: Option<QueuePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<QueuePage>, Error>>;

    fn read_review(
        &self,
        actor: Actor,
        review_id: ReviewId,
        after: Option<RunPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ReviewOverview>, Error>>;

    fn read_run(
        &self,
        actor: Actor,
        run_id: RunId,
        after: Option<SessionPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<RunDetail>, Error>>;
}

impl QueueStore for Core {
    fn queue_readiness(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<QueueReadiness>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().read(|db| {
                let settings = settings::revision(db)?;
                let (projects,total) = db.query_row(
                    "SELECT (SELECT count(*) FROM settings_projects),
                      (SELECT count(*) FROM reviews r JOIN settings_projects p USING(origin,project_id)
                       WHERE r.state='open' AND (EXISTS(SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
                            OR EXISTS(SELECT 1 FROM review_tracking t WHERE t.review_id=r.review_id)))",
                    [],
                    |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?))
                )?;
                snapshot(db,QueueReadiness {
                    settings,projects:projects.try_into().map_err(|_|Error::Internal)?,
                    total_mrs:total.try_into().map_err(|_|Error::Internal)?,
                    sync:refresh::read_sync(db,settings)?,
                })
            }).await
        })
    }
    fn read_queue(
        &self,
        actor: Actor,
        filter: QueueFilter,
        after: Option<QueuePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<QueuePage>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |tx| snapshot(tx, list::queue(tx, actor, filter, after, limit)?))
                .await
        })
    }

    fn read_review(
        &self,
        actor: Actor,
        review_id: ReviewId,
        after: Option<RunPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ReviewOverview>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |tx| {
                    snapshot(tx, overview::overview(tx, actor, review_id, after, limit)?)
                })
                .await
        })
    }

    fn read_run(
        &self,
        actor: Actor,
        run_id: RunId,
        after: Option<SessionPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<RunDetail>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |tx| {
                    snapshot(tx, overview::run_detail(tx, actor, run_id, after, limit)?)
                })
                .await
        })
    }
}

/// The queue's SQL functions: the stage classifier and the queue state.
pub(crate) fn sql_functions(connection: &Connection) -> rusqlite::Result<()> {
    stage::register(connection)
}

/// The queue's revision: every change to what a queue page shows moves it.
pub(crate) fn revision(connection: &Connection) -> Result<Revision, Error> {
    let value = connection.query_row(
        "SELECT revision FROM queue_revision WHERE singleton=1",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    Revision::try_from(value).map_err(|_| Error::Internal)
}

/// Moves the queue's revision, so every page cursor read before is refused.
pub(crate) fn advance(connection: &Connection) -> Result<(), Error> {
    let next = revision(connection)?
        .checked_add(1)
        .ok_or(Error::Internal)?;
    connection.execute(
        "UPDATE queue_revision SET revision=?1 WHERE singleton=1",
        [next.as_sqlite_integer()],
    )?;
    Ok(())
}

/// Forgets what the last refresh found in the boards' scope, keeping the tickets the reviewer's
/// own reviews hold.
pub(crate) fn forget_scope(connection: &Connection) -> Result<(), Error> {
    tracking::retain_current_tickets(connection, None)?;
    connection.execute_batch(
        "DELETE FROM review_discoveries; DELETE FROM scoped_issues; DELETE FROM scoped_sprints;",
    )?;
    Ok(())
}

/// Marks every project's history as not valid: the next scan reads it from the start.
pub(crate) fn invalidate_history(connection: &Connection) -> Result<(), Error> {
    connection.execute("UPDATE project_history SET valid=0 WHERE valid<>0", [])?;
    Ok(())
}

/// Removes the history of every project no longer configured.
pub(crate) fn prune_history(connection: &Connection) -> Result<(), Error> {
    connection.execute(
        "DELETE FROM project_history AS h WHERE NOT EXISTS(
            SELECT 1 FROM settings_projects p WHERE (p.origin,p.project_id)=(h.origin,h.project_id))",
        [],
    )?;
    Ok(())
}

fn check_limit(limit: u16) -> Result<(), Error> {
    if !(1..=MAX_QUEUE_PAGE).contains(&limit) {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

fn page_context(
    connection: &Connection,
    actor: &Actor,
    limit: u16,
    previous: Option<&PageContext>,
) -> Result<PageContext, Error> {
    make_context(connection, actor, limit, previous, None)
}

fn make_context(
    connection: &Connection,
    actor: &Actor,
    limit: u16,
    previous: Option<&PageContext>,
    projection: Option<i64>,
) -> Result<PageContext, Error> {
    let context = PageContext {
        generation: revision(connection)?,
        authority: actor.key(),
        limit,
        projection,
    };
    if previous.is_some_and(|previous| previous != &context) {
        return Err(Error::CursorExpired);
    }
    Ok(context)
}
