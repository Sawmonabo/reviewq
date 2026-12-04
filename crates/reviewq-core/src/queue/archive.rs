//! The archive page: closed and merged reviews by month or by sprint, and the boards' sprint
//! membership behind it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::provider::{BoardId, ProjectId, SprintId};
use reviewq_protocol::ids::{PageCursor, ReviewId, TicketKey};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::{Connection, named_params};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::item::{
    CACHED_ITEM_FROM, Context, ITEM_COLUMNS, SCOPE_PREDICATE, project_review, queue_item,
};
use super::list::SprintPair;
use super::runs::{MR_SEARCH, RUN_IDS, RunCard, read_scope, run_ids, signature};
use super::staging::{self, StagingKind, stage_sprint_tickets};
use super::{PageContext, Queue, check_limit, make_context, projection, sprints};
use crate::Error;
use crate::actor::Actor;
use crate::events::snapshot;
use crate::providers::issue_trackers::provider::{BoardScope, IssueTrackerConnection};
use crate::rows::{parse, text};
use crate::sessions::scope;
use crate::settings;
use crate::settings::ActiveConnections;

const CURSOR: &[u8] = b"reviewq-archived-reviews-v1";
/// As many ticket keys as one membership read asks the issue tracker about.
const BATCH_KEYS: usize = 100;
/// How long a read of the issue tracker is kept when it answered, and when it did not.
const KEPT: Duration = Duration::from_secs(300);
const KEPT_AFTER_FAILURE: Duration = Duration::from_secs(30);

/// What the archive keeps between calls: the boards' membership of each batch of ticket keys a
/// page showed, and the ticket lists of each sprint filter, staged. Each is kept for
/// [`KEPT`], or [`KEPT_AFTER_FAILURE`] when a board did not answer, and read once: a second
/// caller waits for the first.
#[derive(Default)]
pub(super) struct ArchiveCache {
    batches: std::sync::Mutex<BTreeMap<BatchKey, Arc<Mutex<Option<Batch>>>>>,
    filters: std::sync::Mutex<BTreeMap<FilterKey, Arc<Mutex<Option<Filter>>>>>,
}

/// A batch of a page's ticket keys, as one board's membership read is kept.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct BatchKey {
    settings: Revision,
    board: BoardId,
    keys: Vec<TicketKey>,
}

/// What a board answered for one batch: each key's membership, or `None` when it did not.
struct Batch {
    found: Option<Arc<BTreeMap<TicketKey, ArchiveMembership>>>,
    expires: Instant,
}

/// The sprints a filter names, under the settings it was read under.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct FilterKey {
    settings: Revision,
    pairs: Vec<SprintPair>,
}

/// The staged ticket lists of a sprint filter: their owner, the generation that names this
/// read, and the boards a list could not be read from.
struct Filter {
    owner: i64,
    generation: [u8; 16],
    unavailable: BTreeSet<BoardId>,
    expires: Instant,
}

/// The archive page's cursor: where the page ended, under which filter and membership.
#[derive(Deserialize, Serialize)]
struct Cursor {
    context: Context,
    fingerprint: [u8; 32],
    metadata: [u8; 16],
    latest: Option<i64>,
    review: String,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct ArchiveMembership {
    pub pairs: BTreeSet<SprintPair>,
    /// The name of each sprint in `pairs` the tracker named.
    pub names: BTreeMap<SprintId, String>,
    pub complete: bool,
}

pub struct ArchiveBoard {
    pub id: BoardId,
    pub label: String,
    pub available: bool,
}

/// What a page of archived reviews holds of each, for the boards' membership: its project
/// and the tickets it names.
struct Named {
    project: ProjectId,
    keys: BTreeSet<TicketKey>,
}

/// The archive page's filter: the request's values with the sprint pairs sorted and without
/// repeats, and the search text folded.
struct ArchiveFilter {
    search: String,
    from: Option<i64>,
    until: Option<i64>,
    pairs: Vec<SprintPair>,
}

impl ArchiveFilter {
    /// The filter of `request`, with its page size and cursor.
    fn new(request: dto::archive::ArchiveRequest) -> (Self, u16, Option<String>) {
        let mut pairs = request
            .sprint_pairs
            .into_iter()
            .map(|pair| SprintPair {
                board: pair.board_id,
                sprint: pair.sprint_id,
            })
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        pairs.dedup();
        let filter = Self {
            search: request.q.to_lowercase(),
            from: request.from_inclusive_ms,
            until: request.until_exclusive_ms,
            pairs,
        };
        (filter, request.limit, request.cursor)
    }
}

pub struct ArchivePosition {
    pub context: PageContext,
    pub latest: Option<i64>,
    pub review: ReviewId,
}

pub struct ArchiveItem {
    pub card: RunCard,
    pub latest: Option<i64>,
    pub date: Option<ArchiveDate>,
    pub membership: ArchiveMembership,
}

pub enum ArchiveDate {
    Decision,
    Report,
    Followup,
}

pub struct ArchivePage {
    pub items: Vec<ArchiveItem>,
    pub next: Option<ArchivePosition>,
    pub total: u64,
    pub matching: u64,
}

impl Queue<'_> {
    /// The archive page under the request's filter, after the position its cursor holds.
    pub async fn archive(
        &self,
        actor: Actor,
        request: dto::archive::ArchiveRequest,
    ) -> Result<dto::archive::ArchivePageResponse, Error> {
        let (query, limit, cursor) = ArchiveFilter::new(request);
        let cursor = cursor.as_deref();
        let fingerprint = signature(&(
            &query.search,
            query.from,
            query.until,
            query
                .pairs
                .iter()
                .map(|pair| (&pair.board, &pair.sprint))
                .collect::<Vec<_>>(),
        ))?;
        let active = self.core.settings().connections().await?;
        let (staged, generation, unavailable) = if query.pairs.is_empty() {
            (None, [0; 16], BTreeSet::new())
        } else {
            let filter = self.filter(&active, &query.pairs).await?;
            (Some(filter.0), filter.1, filter.2)
        };
        let core = self.core;
        let after = cursor
            .map(|token| {
                let cursor: Cursor = core.decode_cursor(CURSOR, token)?;
                if cursor.fingerprint != fingerprint || cursor.metadata != generation {
                    return Err(Error::CursorExpired);
                }
                Ok(ArchivePosition {
                    context: cursor.context.try_into()?,
                    latest: cursor.latest,
                    review: cursor.review.parse().map_err(|_| Error::InvalidRequest)?,
                })
            })
            .transpose()?;
        let settings = active.revision;
        let page = core
            .store()
            .read(move |db| {
                check_limit(limit)?;
                if settings::revision(db)? != settings {
                    return Err(Error::StaleRevision);
                }
                snapshot(db, archive(db, actor, query, staged, after, limit)?)
            })
            .await?;
        let (mut found, named) = page.value;
        let (memberships, boards) = self.memberships(&active, &named, &unavailable).await?;
        for item in &mut found.items {
            if let Some(membership) = memberships.get(&item.card.review.review_id) {
                item.membership = membership.clone();
            }
        }
        let next = found
            .next
            .map(|position| {
                let token = core.encode_cursor(
                    CURSOR,
                    &Cursor {
                        context: position.context.into(),
                        fingerprint,
                        metadata: generation,
                        latest: position.latest,
                        review: position.review.to_string(),
                    },
                )?;
                PageCursor::new(&token).map_err(|_| Error::Internal)
            })
            .transpose()?;
        let items = found
            .items
            .into_iter()
            .map(|item| {
                let membership = if item.membership.complete {
                    dto::ArchiveMembership::Verified
                } else if !item.membership.pairs.is_empty() {
                    dto::ArchiveMembership::Partial
                } else {
                    dto::ArchiveMembership::Unknown
                };
                Ok(dto::archive::ArchiveItem {
                    card: dto::runs::RunCard {
                        review: project_review(item.card.review)?,
                        run_ids: item.card.runs.into_iter().collect(),
                    },
                    latest_matching_review_at: item
                        .latest
                        .and_then(Timestamp::from_unix_milliseconds),
                    date_source: item.date.map(|source| match source {
                        ArchiveDate::Decision => dto::ArchiveDate::Decision,
                        ArchiveDate::Report => dto::ArchiveDate::Report,
                        ArchiveDate::Followup => dto::ArchiveDate::Followup,
                    }),
                    sprint_names: item
                        .membership
                        .pairs
                        .iter()
                        .filter_map(|pair| {
                            Some(dto::archive::ArchiveSprintName {
                                board_id: pair.board.clone(),
                                sprint_id: pair.sprint.clone(),
                                name: item.membership.names.get(&pair.sprint)?.clone(),
                            })
                        })
                        .collect(),
                    sprint_pairs: item
                        .membership
                        .pairs
                        .into_iter()
                        .map(sprints::project)
                        .collect(),
                    membership,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let boards = boards
            .into_iter()
            .map(|board| dto::archive::ArchiveBoard {
                id: board.id,
                label: board.label,
                available: board.available,
            })
            .collect();
        Ok(Success {
            data: dto::archive::ArchivePage {
                page: Page::new(items, next).ok_or(Error::Internal)?,
                total_archived: SafeCount::new(found.total).ok_or(Error::Internal)?,
                total_matching: SafeCount::new(found.matching).ok_or(Error::Internal)?,
                boards,
            },
            cursor: page.cursor,
        })
    }

    /// The enabled boards' membership of the reviews `named` holds, each board's read of a
    /// batch of their keys from the cache while it holds, and each board with whether it
    /// answered: one in `unavailable` did not answer the sprint filter.
    async fn memberships(
        &self,
        active: &ActiveConnections,
        named: &BTreeMap<ReviewId, Named>,
        unavailable: &BTreeSet<BoardId>,
    ) -> Result<(BTreeMap<ReviewId, ArchiveMembership>, Vec<ArchiveBoard>), Error> {
        let mut boards = Vec::new();
        let mut accumulated = BTreeMap::<ReviewId, (ArchiveMembership, bool, bool)>::new();
        for board in active.scope.boards.iter().filter(|b| b.selection.enabled) {
            let eligible = active.scope.projects_for(board).collect::<BTreeSet<_>>();
            let reviews = named
                .iter()
                .filter(|(_, named)| eligible.contains(&named.project) && !named.keys.is_empty())
                .collect::<Vec<_>>();
            let keys = reviews
                .iter()
                .flat_map(|(_, named)| named.keys.iter().cloned())
                .collect::<Vec<_>>();
            let mut observed = Some(BTreeMap::new());
            for batch in keys.chunks(BATCH_KEYS) {
                let read = match active.tickets.as_deref() {
                    Some(tracker) => {
                        self.batch(tracker, active.revision, board, batch.to_vec())
                            .await?
                    }
                    None => None,
                };
                match (read, observed.as_mut()) {
                    (Some(read), Some(observed)) => observed.extend(
                        read.iter()
                            .map(|(key, membership)| (key.clone(), membership.clone())),
                    ),
                    _ => observed = None,
                }
            }
            boards.push(ArchiveBoard {
                id: board.selection.board_id.clone(),
                label: board.label.clone(),
                available: observed.is_some() && !unavailable.contains(&board.selection.board_id),
            });
            for (review, named) in reviews {
                let (membership, seen, partial) = accumulated.entry(review.clone()).or_default();
                let Some(observed) = &observed else {
                    *partial = true;
                    continue;
                };
                for key in &named.keys {
                    if let Some(item) = observed.get(key) {
                        *seen = true;
                        *partial |= !item.complete;
                        membership.pairs.extend(item.pairs.iter().cloned());
                        membership.names.extend(
                            item.names
                                .iter()
                                .map(|(sprint, name)| (sprint.clone(), name.clone())),
                        );
                    }
                }
            }
        }
        let memberships = accumulated
            .into_iter()
            .map(|(id, (mut membership, seen, partial))| {
                membership.complete = seen && !partial;
                (id, membership)
            })
            .collect();
        Ok((memberships, boards))
    }

    /// What `board` answered for the ticket keys `keys`, from the cache while it holds, or
    /// `None` when it did not answer.
    async fn batch(
        &self,
        tracker: &dyn IssueTrackerConnection,
        settings: Revision,
        board: &BoardScope,
        keys: Vec<TicketKey>,
    ) -> Result<Option<Arc<BTreeMap<TicketKey, ArchiveMembership>>>, Error> {
        let key = BatchKey {
            settings,
            board: board.selection.board_id.clone(),
            keys,
        };
        let cell = {
            let mut batches = self
                .core
                .0
                .queue
                .archive
                .batches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // A batch no caller holds goes once it is no longer kept.
            let now = Instant::now();
            batches.retain(|_, cell| {
                Arc::strong_count(cell) > 1
                    || cell
                        .try_lock()
                        .is_ok_and(|held| held.as_ref().is_some_and(|batch| batch.expires > now))
            });
            batches.entry(key.clone()).or_default().clone()
        };
        let mut held = cell.lock().await;
        if let Some(batch) = held.as_ref().filter(|batch| batch.expires > Instant::now()) {
            return Ok(batch.found.clone());
        }
        let found = match tracker.archive_memberships(board.clone(), key.keys).await {
            Ok(found) => Some(Arc::new(found.into_iter().collect())),
            Err(Error::StaleRevision) => return Err(Error::StaleRevision),
            Err(_) => None,
        };
        let kept = if found.is_some() {
            KEPT
        } else {
            KEPT_AFTER_FAILURE
        };
        *held = Some(Batch {
            found: found.clone(),
            expires: Instant::now() + kept,
        });
        Ok(found)
    }

    /// The owner of the staged ticket lists of the sprints `pairs` name, from the cache while
    /// it holds, with the generation that names that read and the boards a list could not be
    /// read from. A pair of a board that is not an enabled scrum board names no ticket.
    async fn filter(
        &self,
        active: &ActiveConnections,
        pairs: &[SprintPair],
    ) -> Result<(i64, [u8; 16], BTreeSet<BoardId>), Error> {
        let core = self.core;
        let key = FilterKey {
            settings: active.revision,
            pairs: pairs.to_vec(),
        };
        let (cell, gone) = {
            let mut filters = core
                .0
                .queue
                .archive
                .filters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // A filter no caller holds goes once it is no longer kept, and its staged lists
            // with it.
            let now = Instant::now();
            let mut gone = Vec::new();
            filters.retain(|_, cell| {
                if Arc::strong_count(cell) > 1 {
                    return true;
                }
                let Ok(held) = cell.try_lock() else {
                    return true;
                };
                match held.as_ref() {
                    Some(filter) if filter.expires > now => true,
                    Some(filter) => {
                        gone.push(filter.owner);
                        false
                    }
                    None => false,
                }
            });
            (filters.entry(key).or_default().clone(), gone)
        };
        for owner in gone {
            staging::discard(core, owner).await?;
        }
        let mut held = cell.lock().await;
        if let Some(filter) = held
            .as_ref()
            .filter(|filter| filter.expires > Instant::now())
        {
            return Ok((filter.owner, filter.generation, filter.unavailable.clone()));
        }
        if let Some(stale) = held.take() {
            staging::discard(core, stale.owner).await?;
        }
        let owner = staging::open(core, StagingKind::ArchiveFilter).await?;
        let mut unavailable = BTreeSet::new();
        for pair in pairs {
            let Some(board) = active.scope.boards.iter().find(|board| {
                board.selection.enabled
                    && board.board_type == BoardType::Scrum
                    && board.selection.board_id == pair.board
            }) else {
                continue;
            };
            let read = match active.tickets.as_deref() {
                Some(tracker) => {
                    stage_sprint_tickets(core, tracker, owner, board, &pair.sprint, true).await
                }
                None => Err(Error::Unavailable),
            };
            match read {
                Ok(()) => {}
                Err(Error::StaleRevision) => {
                    staging::discard(core, owner).await?;
                    return Err(Error::StaleRevision);
                }
                Err(_) => {
                    unavailable.insert(pair.board.clone());
                }
            }
        }
        let mut generation = [0; 16];
        getrandom::fill(&mut generation).map_err(|_| Error::Internal)?;
        let kept = if unavailable.is_empty() {
            KEPT
        } else {
            KEPT_AFTER_FAILURE
        };
        *held = Some(Filter {
            owner,
            generation,
            unavailable: unavailable.clone(),
            expires: Instant::now() + kept,
        });
        Ok((owner, generation, unavailable))
    }
}

/// The archive page under `filter` after `after`, and what each of its reviews names. With
/// `staged`, only reviews that name a ticket of the sprint lists staged under it on a board
/// their project is matched on.
fn archive(
    db: &Connection,
    actor: Actor,
    filter: ArchiveFilter,
    staged: Option<i64>,
    after: Option<ArchivePosition>,
    limit: u16,
) -> Result<(ArchivePage, BTreeMap<ReviewId, Named>), Error> {
    let access = scope(db, &actor)?;
    let (code, owner) = read_scope(&access);
    let observation = projection::projection(db)?;
    let context = make_context(
        db,
        &actor,
        limit,
        after.as_ref().map(|row| &row.context),
        Some(observation),
    )?;
    let search = filter.search;
    let scope = SCOPE_PREDICATE
        .replace("?1", ":code")
        .replace("?2", ":owner");
    let sql=format!(
        "WITH active_archive AS MATERIALIZED(
           SELECT r.review_id FROM reviews r JOIN queue_projection f USING(review_id)
           WHERE ({scope}) AND r.state<>'open' AND f.run_id IS NOT NULL),
         selected AS MATERIALIZED(
           SELECT r.review_id FROM reviews r JOIN active_archive a USING(review_id)
           WHERE ({MR_SEARCH}) AND (:staged IS NULL OR EXISTS (
             SELECT 1 FROM (SELECT ticket_key FROM retained_review_tickets WHERE review_id=r.review_id
                 UNION SELECT ticket_key FROM scoped_review_issues WHERE review_id=r.review_id) k
               JOIN staged_sprint_tickets t ON (t.owner,t.ticket_key)=(:staged,k.ticket_key)
               JOIN settings_boards b ON b.board_id=t.board_id AND b.enabled=1
               JOIN settings_repositories p ON p.project_id=r.project_id
             WHERE p.board_selection='any' OR p.project_id IN (SELECT value FROM json_each(b.projects))))),
         times AS (
            SELECT d.review_id,d.reviewed_at_ms AS date,'decision' AS origin FROM review_decision_receipts d
            JOIN selected s USING(review_id)
            WHERE d.operation IN ('review_decision','terminal_review_decision') AND d.reviewed_at_ms IS NOT NULL
            UNION ALL
            SELECT x.review_id,v.published_at_ms,'report' FROM selected s JOIN runs x USING(review_id)
            JOIN report_versions v USING(run_id)
            WHERE v.kind<>'selected_threads' AND v.attention_receipt_id=v.receipt_id
            UNION ALL
            SELECT f.review_id,f.completed_at_ms,'followup' FROM followup_results f JOIN selected s USING(review_id)),
         ranked AS (
            SELECT review_id,date,origin,row_number() OVER(PARTITION BY review_id ORDER BY date DESC,origin) AS ordinal
            FROM times WHERE (:from IS NULL OR date>=:from) AND (:until IS NULL OR date<:until)),
         matches AS MATERIALIZED(
            SELECT s.review_id,t.date,t.origin FROM selected s LEFT JOIN ranked t ON t.review_id=s.review_id AND t.ordinal=1
            WHERE t.date IS NOT NULL OR (:from IS NULL AND :until IS NULL))"
    );
    let args = named_params! {":code":code,":owner":owner,":search":search,
    ":staged":staged,":from":filter.from,":until":filter.until};
    let (total, matching) = db
        .prepare_cached(&format!(
            "{sql} SELECT (SELECT count(*) FROM active_archive),
        (SELECT count(*) FROM matches)"
        ))?
        .query_row(args, |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
    let (date, id) = after.as_ref().map_or((i64::MAX, ""), |pos| {
        (pos.latest.unwrap_or(i64::MIN), pos.review.as_str())
    });
    let wanted = limit + 1;
    let next_args = named_params! {":date":date,":id":id,":limit":wanted};
    let mut params = args.to_vec();
    params.extend_from_slice(next_args);
    let query=format!(
        "{sql}, page AS (
            SELECT * FROM matches WHERE coalesce(date,-9223372036854775808)<:date
              OR (coalesce(date,-9223372036854775808)=:date AND review_id>:id)
            ORDER BY coalesce(date,-9223372036854775808) DESC,review_id LIMIT :limit)
         SELECT {ITEM_COLUMNS},{RUN_IDS},p.date,p.origin {CACHED_ITEM_FROM} JOIN page p ON p.review_id=r.review_id
         ORDER BY coalesce(p.date,-9223372036854775808) DESC,r.review_id"
    );
    let mut statement = db.prepare_cached(&query)?;
    let mut rows = statement.query(params.as_slice())?;
    let mut items = Vec::new();
    let mut more = false;
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            more = true;
            break;
        }
        let review = queue_item(row)?;
        let date = match row
            .get_ref(32)?
            .as_str_or_null()
            .map_err(|_| Error::Internal)?
        {
            Some("decision") => Some(ArchiveDate::Decision),
            Some("report") => Some(ArchiveDate::Report),
            Some("followup") => Some(ArchiveDate::Followup),
            None => None,
            _ => return Err(Error::Internal),
        };
        items.push(ArchiveItem {
            card: RunCard {
                review,
                runs: run_ids(text(row, 30)?)?,
            },
            latest: row.get(31)?,
            date,
            membership: ArchiveMembership::default(),
        });
    }
    let next = items.last().filter(|_| more).map(|row| ArchivePosition {
        context,
        latest: row.latest,
        review: row.card.review.review_id.clone(),
    });
    drop(rows);
    super::focus::hydrate(db, items.iter_mut().map(|item| &mut item.card.review))?;
    let named = named(db, &items)?;
    let page = ArchivePage {
        items,
        next,
        total: total.try_into().map_err(|_| Error::Internal)?,
        matching: matching.try_into().map_err(|_| Error::Internal)?,
    };
    Ok((page, named))
}

/// The project of each review of `items` and the tickets it names, kept or matched, read in
/// one statement for the page.
fn named(db: &Connection, items: &[ArchiveItem]) -> Result<BTreeMap<ReviewId, Named>, Error> {
    let ids = serde_json::to_string(
        &items
            .iter()
            .map(|item| item.card.review.review_id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|_| Error::Internal)?;
    let mut statement = db.prepare_cached(
        "SELECT r.review_id,r.project_id,(SELECT json_group_array(ticket_key) FROM (
             SELECT ticket_key FROM retained_review_tickets WHERE review_id=r.review_id
             UNION SELECT ticket_key FROM scoped_review_issues WHERE review_id=r.review_id))
         FROM json_each(?1) j JOIN reviews r ON r.review_id=j.value",
    )?;
    let mut rows = statement.query([ids])?;
    let mut named = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let keys = serde_json::from_str::<Vec<String>>(text(row, 2)?)
            .map_err(|_| Error::Internal)?
            .iter()
            .map(|key| parse(key))
            .collect::<Result<BTreeSet<_>, _>>()?;
        named.insert(
            parse(text(row, 0)?)?,
            Named {
                project: parse(text(row, 1)?)?,
                keys,
            },
        );
    }
    Ok(named)
}
