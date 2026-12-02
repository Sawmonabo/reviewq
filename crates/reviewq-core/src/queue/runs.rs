//! The run cards page: the reviews with a run, by stage.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::{self as dto, RunStage};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{PageCursor, ReviewId, RunId};
use reviewq_protocol::reply::{Page, Success};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::list::{
    CACHED_ITEM_FROM, Context, ITEM_COLUMNS, QueueItem, SCOPE_PREDICATE, project_review, queue_item,
};
use super::reviews::{ReadScope, scope};
use super::{PageContext, Queue, check_limit, make_context, projection};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::rows::{parse, text};

const RUNS: &[u8] = b"reviewq-run-cards-v1";

pub(super) const MR_SEARCH: &str = "(:search='' OR instr(reviewq_fold(r.title),:search)>0
      OR instr(reviewq_fold(r.project_path),:search)>0
      OR instr(reviewq_fold(coalesce(r.author_username,'')),:search)>0
      OR EXISTS (SELECT 1 FROM scoped_review_issues a JOIN scoped_issues i USING(board_id,ticket_key)
          WHERE a.review_id=r.review_id AND (instr(reviewq_fold(i.ticket_key),:search)>0 OR instr(reviewq_fold(i.title),:search)>0))
      OR EXISTS (SELECT 1 FROM retained_review_tickets i WHERE i.review_id=r.review_id
          AND (instr(reviewq_fold(i.ticket_key),:search)>0 OR instr(reviewq_fold(i.title),:search)>0)))";
pub(super) const RUN_IDS: &str = "(SELECT json_group_array(run_id) FROM (
    SELECT run_id FROM runs WHERE review_id=r.review_id ORDER BY started_at_ms DESC,run_id DESC LIMIT 25))";

pub struct RunCardsFilter {
    pub stage: Option<RunStage>,
    pub reason: Option<String>,
    pub has_questions: Option<bool>,
    pub search: String,
}

pub struct RunCardsPosition {
    pub context: PageContext,
    pub activity: i64,
    pub review: ReviewId,
}

pub struct RunCard {
    pub review: QueueItem,
    pub runs: Vec<RunId>,
}

pub struct RunCards {
    pub items: Vec<RunCard>,
    pub next: Option<RunCardsPosition>,
    pub counts: StageCounts,
    pub total: u64,
}

#[derive(Default)]
pub struct StageCounts {
    pub needs_input: u64,
    pub working: u64,
    pub waiting: u64,
    pub archived: u64,
}

/// The run cards page's cursor: where the page ended, under which filter.
#[derive(Deserialize, Serialize)]
struct RunPosition {
    context: Context,
    filter: [u8; 32],
    activity: i64,
    review: String,
}

pub trait WorkspaceQueue: Send + Sync {
    fn run_cards(
        &self,
        actor: Actor,
        filter: RunCardsFilter,
        after: Option<RunCardsPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<RunCards>, Error>>;
}

impl WorkspaceQueue for Core {
    fn run_cards(
        &self,
        actor: Actor,
        filter: RunCardsFilter,
        after: Option<RunCardsPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<RunCards>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |db| snapshot(db, cards(db, actor, filter, after, limit)?))
                .await
        })
    }
}

impl Queue<'_> {
    /// The run cards page under `filter`, after the position `cursor` holds.
    pub async fn runs(
        &self,
        actor: Actor,
        filter: RunCardsFilter,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<dto::runs::RunCardsResponse, Error> {
        if filter.search.chars().count() > 200 {
            return Err(Error::InvalidRequest);
        }
        if !(1..=super::MAX_QUEUE_PAGE).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let stage = filter.stage;
        let signed = signature(&(
            stage.map(RunStage::as_str),
            filter.reason.as_deref(),
            filter.has_questions,
            &filter.search,
        ))?;
        let core = self.core;
        let after = cursor
            .map(|token| {
                let position: RunPosition = core.decode_cursor(RUNS, token)?;
                if position.filter != signed {
                    return Err(Error::CursorExpired);
                }
                Ok(RunCardsPosition {
                    context: position.context.try_into()?,
                    activity: position.activity,
                    review: position.review.parse().map_err(|_| Error::InvalidRequest)?,
                })
            })
            .transpose()?;
        let page = core.run_cards(actor, filter, after, limit).await?;
        let next = page
            .value
            .next
            .map(|position| {
                let token = core.encode_cursor(
                    RUNS,
                    &RunPosition {
                        context: position.context.into(),
                        filter: signed,
                        activity: position.activity,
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
                Ok(dto::runs::RunCard {
                    review: project_review(&item.review)?,
                    run_ids: item.runs.into_iter().collect(),
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let counts = page.value.counts;
        Ok(Success {
            data: dto::runs::RunCards {
                page: Page::new(items, next).ok_or(Error::Internal)?,
                stage_counts: dto::runs::StageCounts {
                    needs_input: SafeCount::new(counts.needs_input).ok_or(Error::Internal)?,
                    working: SafeCount::new(counts.working).ok_or(Error::Internal)?,
                    waiting: SafeCount::new(counts.waiting).ok_or(Error::Internal)?,
                    archived: SafeCount::new(counts.archived).ok_or(Error::Internal)?,
                },
                total_matching: SafeCount::new(page.value.total).ok_or(Error::Internal)?,
            },
            cursor: page.cursor,
        })
    }
}

/// The SHA-256 of a page filter's JSON, which its cursor carries so a cursor is refused under
/// another filter.
pub(super) fn signature(value: &impl Serialize) -> Result<[u8; 32], Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Internal)?;
    Ok(Sha256::digest(bytes).into())
}

pub(super) fn run_ids(value: &str) -> Result<Vec<RunId>, Error> {
    serde_json::from_str::<Vec<String>>(value)
        .map_err(|_| Error::Internal)?
        .iter()
        .map(|id| parse(id))
        .collect()
}

pub(super) fn read_scope(access: &ReadScope) -> (i64, Option<&str>) {
    match access {
        ReadScope::Local => (0, None),
        ReadScope::Agent => (1, None),
        ReadScope::Review(review) => (2, Some(review.as_str())),
    }
}

fn cards(
    db: &Connection,
    actor: Actor,
    filter: RunCardsFilter,
    after: Option<RunCardsPosition>,
    limit: u16,
) -> Result<RunCards, Error> {
    if filter.search.chars().count() > 200
        || filter.reason.as_ref().is_some_and(|value| {
            value.is_empty()
                || value.len() > 64
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        })
    {
        return Err(Error::InvalidRequest);
    }
    let access = scope(db, &actor)?;
    let (code, owner) = read_scope(&access);
    let generation = projection::projection(db)?;
    let context = make_context(
        db,
        &actor,
        limit,
        after.as_ref().map(|position| &position.context),
        Some(generation),
    )?;
    let search = filter.search.to_lowercase();
    let source = format!("({SCOPE_PREDICATE}) AND f.run_id IS NOT NULL AND {MR_SEARCH}");
    let mut summary = db.prepare_cached(&format!(
        "SELECT substr(f.stage_reason,1,instr(f.stage_reason,'/')-1),count(*)
         {CACHED_ITEM_FROM} WHERE {source} GROUP BY 1"
    ))?;
    let mut rows = summary.query(params![code, owner, search])?;
    let mut counts = StageCounts::default();
    while let Some(row) = rows.next()? {
        let count = positive(row.get(1)?)?;
        match text(row, 0)? {
            "needs_input" => counts.needs_input = count,
            "working" => counts.working = count,
            "waiting" => counts.waiting = count,
            "archived" => counts.archived = count,
            _ => return Err(Error::Internal),
        }
    }
    let stage = filter.stage.map(RunStage::as_str);
    let narrowed = format!(
        "{source} AND (?4 IS NULL OR f.stage_reason LIKE ?4||'/%')
        AND (?5 IS NULL OR substr(f.stage_reason,instr(f.stage_reason,'/')+1)=?5)
        AND (?6 IS NULL OR f.has_questions=?6)"
    );
    let total: i64 = db
        .prepare_cached(&format!(
            "SELECT count(*) {CACHED_ITEM_FROM} WHERE {narrowed}"
        ))?
        .query_row(
            params![
                code,
                owner,
                search,
                stage,
                filter.reason,
                filter.has_questions
            ],
            |row| row.get(0),
        )?;
    let (activity, id) = after.as_ref().map_or((i64::MAX, ""), |position| {
        (position.activity, position.review.as_str())
    });
    let mut statement = db.prepare_cached(&format!(
        "SELECT {ITEM_COLUMNS},{RUN_IDS} {CACHED_ITEM_FROM} WHERE {narrowed}
           AND (f.last_activity<?7 OR (f.last_activity=?7 AND r.review_id>?8))
         ORDER BY f.last_activity DESC,r.review_id LIMIT ?9"
    ))?;
    let mut rows = statement.query(params![
        code,
        owner,
        search,
        stage,
        filter.reason,
        filter.has_questions,
        activity,
        id,
        limit + 1
    ])?;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        selected.push(RunCard {
            review: queue_item(row)?,
            runs: run_ids(text(row, 30)?)?,
        });
    }
    let next = if selected.len() > usize::from(limit) {
        selected.pop();
        selected.last().map(|item| RunCardsPosition {
            context,
            activity: item.review.signals.last_activity_ms,
            review: item.review.review_id.clone(),
        })
    } else {
        None
    };
    super::focus::hydrate(db, selected.iter_mut().map(|item| &mut item.review))?;
    Ok(RunCards {
        items: selected,
        next,
        counts,
        total: positive(total)?,
    })
}

fn positive(value: i64) -> Result<u64, Error> {
    value.try_into().map_err(|_| Error::Internal)
}
