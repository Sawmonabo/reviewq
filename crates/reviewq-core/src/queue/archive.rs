//! The archive page: closed and merged reviews by month or by sprint, and the boards' sprint
//! membership behind it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue as dto;
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::provider::{ProjectId, UpstreamIdDto};
use reviewq_protocol::ids::{PageCursor, ReviewId, TicketKey};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_utils::wait;
use rusqlite::{Connection, named_params};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::list::{
    CACHED_ITEM_FROM, Context, ITEM_COLUMNS, SCOPE_PREDICATE, SprintPair, project_review,
    queue_item,
};
use super::reviews::scope;
use super::runs::{MR_SEARCH, RUN_IDS, RunCard, read_scope, run_ids, signature};
use super::{LOCK_WAIT, PageContext, Queue, check_limit, make_context, projection, sprints};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::issue_trackers::provider::IssueTrackerConnection;
use crate::rows::{parse, text};
use crate::settings::workspace::WorkspaceScope;
use crate::settings::{self, RuntimeSources};

const CURSOR: &[u8] = b"reviewq-archived-reviews-v1";

/// The boards' membership of the archived reviews, kept for 300 seconds when every board
/// answered and for 30 when one did not. One entry, for the scope it was read under.
#[derive(Default)]
pub(super) struct ArchiveCache {
    current: Mutex<Option<CachedMetadata>>,
}

struct CachedMetadata {
    coverage: Arc<ArchiveScope>,
    membership: Arc<ArchiveMetadata>,
    generation: [u8; 16],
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

#[derive(Eq, PartialEq)]
pub struct ArchiveScope {
    pub settings: Revision,
    pub targets: Vec<ArchiveTarget>,
    pub limited: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveTarget {
    pub review: ReviewId,
    pub project: ProjectId,
    pub keys: BTreeSet<TicketKey>,
    pub complete: bool,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct ArchiveMembership {
    pub pairs: BTreeSet<SprintPair>,
    pub complete: bool,
}

pub struct ArchiveBoard {
    pub id: u64,
    pub label: String,
    pub available: bool,
}

pub struct ArchiveMetadata {
    pub boards: Vec<ArchiveBoard>,
    pub membership: BTreeMap<ReviewId, ArchiveMembership>,
}

pub struct ArchiveFilter {
    pub search: String,
    pub from: Option<i64>,
    pub until: Option<i64>,
    pub pairs: Vec<SprintPair>,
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

pub trait ArchiveStore: Send + Sync {
    fn archive_scope(&self, actor: Actor) -> BoxFuture<'_, Result<Snapshot<ArchiveScope>, Error>>;
    fn read_archive(
        &self,
        actor: Actor,
        captured: Arc<ArchiveScope>,
        filter: ArchiveFilter,
        metadata: Arc<ArchiveMetadata>,
        after: Option<ArchivePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ArchivePage>, Error>>;
}

impl ArchiveStore for Core {
    fn archive_scope(&self, actor: Actor) -> BoxFuture<'_, Result<Snapshot<ArchiveScope>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| snapshot(db, archive_scope(db, actor)?))
                .await
        })
    }
    fn read_archive(
        &self,
        actor: Actor,
        captured: Arc<ArchiveScope>,
        filter: ArchiveFilter,
        metadata: Arc<ArchiveMetadata>,
        after: Option<ArchivePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ArchivePage>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |db| {
                    if &archive_scope(db, actor.clone())? != captured.as_ref() {
                        return Err(Error::StaleRevision);
                    }
                    snapshot(db, archive(db, actor, filter, &metadata, after, limit)?)
                })
                .await
        })
    }
}

impl Queue<'_> {
    /// The archive page under `query`, after the position `cursor` holds.
    pub async fn archive(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        query: ArchiveFilter,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<dto::archive::ArchivePageResponse, Error> {
        let fingerprint = signature(&(
            &query.search,
            query.from,
            query.until,
            query
                .pairs
                .iter()
                .map(|pair| (pair.board, pair.sprint))
                .collect::<Vec<_>>(),
        ))?;
        let (scope, metadata, generation) = self.metadata(sources, &actor).await?;
        let generation = if query.pairs.is_empty() {
            [0; 16]
        } else {
            generation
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
        let limited = scope.limited;
        let page = core
            .read_archive(actor, scope, query, metadata.clone(), after, limit)
            .await?;
        let next = page
            .value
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
        let items = page
            .value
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
                        review: project_review(&item.card.review)?,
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
                    sprint_pairs: item
                        .membership
                        .pairs
                        .into_iter()
                        .map(sprints::project)
                        .collect::<Result<_, _>>()?,
                    membership,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let boards = metadata
            .boards
            .iter()
            .map(|board| {
                Ok(dto::archive::ArchiveBoard {
                    id: UpstreamIdDto::try_from(board.id).map_err(|_| Error::Internal)?,
                    label: board.label.clone(),
                    available: board.available && !limited,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(Success {
            data: dto::archive::ArchivePage {
                page: Page::new(items, next).ok_or(Error::Internal)?,
                total_archived: SafeCount::new(page.value.total).ok_or(Error::Internal)?,
                total_matching: SafeCount::new(page.value.matching).ok_or(Error::Internal)?,
                boards,
            },
            cursor: page.cursor,
        })
    }

    /// The archive's scope and the boards' membership of it, from the cache while it holds
    /// for the same scope. The cache's lock is held until both are read.
    async fn metadata(
        &self,
        sources: &RuntimeSources,
        actor: &Actor,
    ) -> Result<(Arc<ArchiveScope>, Arc<ArchiveMetadata>, [u8; 16]), Error> {
        let mut cache = wait::until(
            tokio::time::Instant::now() + LOCK_WAIT,
            self.core.0.queue.archive.current.lock(),
        )
        .await
        .map_err(|_| Error::Busy)?;
        let scope = self.core.archive_scope(actor.clone()).await?.value;
        let active = sources.current().await?;
        if scope.settings != active.revision {
            return Err(Error::StaleRevision);
        }
        if let Some(cached) = cache
            .as_ref()
            .filter(|cached| cached.coverage.as_ref() == &scope && cached.expires > Instant::now())
        {
            return Ok((
                cached.coverage.clone(),
                cached.membership.clone(),
                cached.generation,
            ));
        }
        let membership =
            read_archive_metadata(&active.scope, active.tickets.as_deref(), &scope.targets).await?;
        let ttl = if membership.boards.iter().all(|board| board.available) {
            300
        } else {
            30
        };
        let generation = if let Some(previous) = cache.as_ref().filter(|previous| {
            previous.coverage.as_ref() == &scope
                && previous.membership.membership == membership.membership
        }) {
            previous.generation
        } else {
            let mut next = [0; 16];
            getrandom::fill(&mut next).map_err(|_| Error::Internal)?;
            next
        };
        let scope = Arc::new(scope);
        let membership = Arc::new(membership);
        *cache = Some(CachedMetadata {
            coverage: scope.clone(),
            membership: membership.clone(),
            generation,
            expires: Instant::now() + Duration::from_secs(ttl),
        });
        Ok((scope, membership, generation))
    }
}

async fn read_archive_metadata(
    scope: &WorkspaceScope,
    source: Option<&dyn IssueTrackerConnection>,
    targets: &[ArchiveTarget],
) -> Result<ArchiveMetadata, Error> {
    let mut boards = Vec::new();
    let mut accumulated = BTreeMap::<ReviewId, (ArchiveMembership, bool, bool)>::new();
    for board in scope.boards.iter().filter(|b| b.selection.enabled) {
        let id = board.selection.board_id;
        let eligible = scope.projects_for(board).collect::<BTreeSet<_>>();
        let reviews = targets
            .iter()
            .filter(|target| eligible.contains(&target.project) && !target.keys.is_empty())
            .collect::<Vec<_>>();
        let keys = reviews
            .iter()
            .flat_map(|target| target.keys.iter().cloned())
            .collect::<BTreeSet<_>>();
        let observed = match source {
            Some(source) if !keys.is_empty() => match source
                .archive_memberships(board.clone(), keys.into_iter().collect())
                .await
            {
                Ok(found) => Some(found.into_iter().collect::<BTreeMap<_, _>>()),
                Err(Error::StaleRevision) => return Err(Error::StaleRevision),
                Err(_) => None,
            },
            Some(_) => Some(BTreeMap::new()),
            None => None,
        };
        boards.push(ArchiveBoard {
            id,
            label: board.label.clone(),
            available: observed.is_some(),
        });
        for target in reviews {
            let (membership, seen, partial) = accumulated.entry(target.review.clone()).or_default();
            *partial |= !target.complete;
            if let Some(observed) = &observed {
                for key in &target.keys {
                    if let Some(item) = observed.get(key) {
                        *seen = true;
                        *partial |= !item.complete;
                        membership.pairs.extend(item.pairs.iter().copied());
                    }
                }
            } else {
                *partial = true;
            }
        }
    }
    let membership = accumulated
        .into_iter()
        .map(|(id, (mut membership, seen, partial))| {
            membership.complete = seen && !partial;
            (id, membership)
        })
        .collect();
    Ok(ArchiveMetadata { boards, membership })
}

fn archive_scope(db: &Connection, actor: Actor) -> Result<ArchiveScope, Error> {
    let access = scope(db, &actor)?;
    let (code, owner) = read_scope(&access);
    let sql = format!(
        "SELECT r.review_id,r.project_id,
       (SELECT json_group_array(ticket_key) FROM (
          SELECT ticket_key FROM retained_review_tickets WHERE review_id=r.review_id
          UNION SELECT ticket_key FROM scoped_review_issues WHERE review_id=r.review_id
          ORDER BY ticket_key LIMIT 65))
       FROM reviews r WHERE {SCOPE_PREDICATE} AND r.state<>'open'
          AND EXISTS(SELECT 1 FROM settings_projects q WHERE (q.origin,q.project_id)=(r.origin,r.project_id))
          AND EXISTS(SELECT 1 FROM runs x WHERE x.review_id=r.review_id)
       ORDER BY r.review_id LIMIT 4097"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(rusqlite::params![code, owner])?;
    let mut targets = Vec::new();
    let mut keys = HashSet::new();
    let mut limited = false;
    while let Some(row) = rows.next()? {
        let mut ticket_keys =
            serde_json::from_str::<Vec<String>>(text(row, 2)?).map_err(|_| Error::Internal)?;
        if targets.len() >= 4096 {
            limited = true;
            break;
        }
        let complete = ticket_keys.len() <= 64;
        ticket_keys.truncate(64);
        keys.extend(ticket_keys.iter().cloned());
        if keys.len() > 8192 {
            limited = true;
            break;
        }
        targets.push(ArchiveTarget {
            review: parse(text(row, 0)?)?,
            project: ProjectId::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?,
            keys: ticket_keys
                .iter()
                .map(|key| parse(key))
                .collect::<Result<BTreeSet<_>, _>>()?,
            complete,
        });
    }
    Ok(ArchiveScope {
        settings: settings::revision(db)?,
        targets,
        limited,
    })
}

fn archive(
    db: &Connection,
    actor: Actor,
    filter: ArchiveFilter,
    metadata: &ArchiveMetadata,
    after: Option<ArchivePosition>,
    limit: u16,
) -> Result<ArchivePage, Error> {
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
    let restrict = !filter.pairs.is_empty();
    let allowed = metadata
        .membership
        .iter()
        .filter(|(_, membership)| {
            filter
                .pairs
                .iter()
                .any(|pair| membership.pairs.contains(pair))
        })
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    let allowed = serde_json::to_string(&allowed).map_err(|_| Error::Internal)?;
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
           WHERE ({MR_SEARCH}) AND (:restrict=0 OR r.review_id IN (SELECT value FROM json_each(:allowed)))),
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
    ":restrict":restrict,":allowed":allowed,":from":filter.from,":until":filter.until};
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
        let membership = metadata
            .membership
            .get(&review.review_id)
            .cloned()
            .unwrap_or_default();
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
            membership,
        });
    }
    let next = items.last().filter(|_| more).map(|row| ArchivePosition {
        context,
        latest: row.latest,
        review: row.card.review.review_id.clone(),
    });
    drop(rows);
    super::focus::hydrate(db, items.iter_mut().map(|item| &mut item.card.review))?;
    Ok(ArchivePage {
        items,
        next,
        total: total.try_into().map_err(|_| Error::Internal)?,
        matching: matching.try_into().map_err(|_| Error::Internal)?,
    })
}
