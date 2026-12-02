//! The queue page: its filter, order and facets, and the columns of each listed review.

use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::reports::Coverage;
use reviewq_protocol::api::sessions::HostProviderDto;
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{GitSha, PageCursor, ReviewId, RunId, SessionKey, TicketKey};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::{Connection, Row, ToSql, named_params};
use serde::{Deserialize, Serialize};

use super::refresh::{SourceSync, queue_sync, read_sync};
use super::reviews::{row_identity, scope};
use super::runs::{MR_SEARCH, read_scope, signature};
use super::{PageContext, Queue, QueueStore, make_context, projection};
use crate::Error;
use crate::actor::Actor;
use crate::decisions::{self, Decision};
use crate::hosts::HostPhase;
use crate::hosts::identity::HostProvider;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::rows::{parse, parsed, parsed_optional, text};
use crate::settings::workspace::{MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES};
use crate::settings::{self, RuntimeSources};

const CURSOR: &[u8] = b"reviewq-queue-filter-v1";

pub(super) const ITEM_COLUMNS: &str =
    "r.review_id, r.origin, r.project_id, r.iid, r.project_path, r.title, r.head_sha, r.state, r.updated_at_ms,
     (SELECT count(*) FROM runs WHERE runs.review_id=r.review_id),
     coalesce(d.revision, 0), d.disposition, d.reviewed_sha, d.reviewed_at_ms,
     (SELECT json_group_array(json_array(ticket_key,title)) FROM (
         SELECT ticket_key, coalesce(min(CASE WHEN retained THEN title END), min(title)) AS title
         FROM (
             SELECT i.ticket_key, i.title, 0 AS retained FROM scoped_review_issues si
             JOIN scoped_issues i USING(board_id,ticket_key) WHERE si.review_id=r.review_id
             UNION ALL SELECT ticket_key, title, 1 FROM retained_review_tickets WHERE review_id=r.review_id
         ) GROUP BY ticket_key ORDER BY ticket_key)), r.author_id, r.author_username, r.draft,
     f.own, f.personal_approval, f.our_comments, f.unread_replies, f.has_questions,
     f.stage_reason, f.queue_state, f.focus_run, f.focus_session, f.full_mr_reviewed_sha, f.coverage, f.last_activity";
pub(super) const ITEM_FROM: &str =
    "FROM reviews AS r LEFT JOIN review_decisions AS d USING(review_id)
                         JOIN review_activity AS f ON f.review_id=r.review_id";
pub(super) const CACHED_ITEM_FROM: &str =
    "FROM reviews AS r LEFT JOIN review_decisions AS d USING(review_id)
                         JOIN queue_projection AS f ON f.review_id=r.review_id";
pub(super) const SCOPE_PREDICATE: &str =
    "(((?1 = 0 OR ?1 = 1)
       AND EXISTS (SELECT 1 FROM settings_projects c WHERE c.origin=r.origin AND c.project_id=r.project_id)
       AND (EXISTS (SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
            OR EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id)))
      OR (?1 = 0 AND EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id))
      OR (?1 = 2 AND r.review_id=?2))";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuePosition {
    pub context: PageContext,
    pub key: QueueSortKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactTicket {
    pub key: TicketKey,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnmatchedTicket {
    pub ticket: CompactTicket,
    pub status: String,
    pub assignee: Option<String>,
    pub priority: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QueueListItem {
    Review(Box<QueueItem>),
    Unmatched(UnmatchedTicket),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueueItem {
    pub review_id: ReviewId,
    pub source: ReviewSource,
    pub tickets: Vec<CompactTicket>,
    pub registered_lead_count: u64,
    pub decision: Decision,
    pub signals: ReviewSignals,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSignals {
    pub own: bool,
    pub personal_approval: Option<bool>,
    pub our_comments: u64,
    pub unread_replies: u64,
    pub has_questions: bool,
    pub stage_reason: Option<String>,
    pub queue_state: String,
    pub run: Option<RunId>,
    pub focus: Option<SessionKey>,
    pub focused_provider: Option<HostProvider>,
    pub focused_lead_name: Option<String>,
    pub focused_activity: Option<HostPhase>,
    pub registered_providers: Vec<HostProvider>,
    pub unread_non_reply_count: u64,
    pub focused_launch: Option<FocusedLaunch>,
    pub focused_report_reviewed_sha: Option<GitSha>,
    pub full_mr_reviewed_sha: Option<GitSha>,
    pub coverage: Option<String>,
    pub last_activity_ms: i64,
}

/// Original invocation settings for the focused run's managed launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FocusedLaunch {
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuePage {
    pub items: Vec<QueueListItem>,
    pub next: Option<QueuePosition>,
    pub total: u64,
    pub total_mrs: u64,
    pub facets: QueueFacets,
    pub settings_revision: Revision,
    pub sync: SourceSync,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SprintPair {
    pub board: u64,
    pub sprint: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SprintFilter {
    #[default]
    Active,
    Any,
    None,
    Selected,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum QueueOwnership {
    #[default]
    Others,
    Mine,
    All,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum QueuePhase {
    AllOpen,
    #[default]
    NeedsReview,
    Followup,
    WaitingAuthor,
    Reviewed,
    Archive,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum QueueOrder {
    #[default]
    Recent,
    Oldest,
    Author,
    Ticket,
}

#[derive(Default)]
pub struct QueueFilter {
    pub empty_scope: bool,
    pub boards: Vec<u64>,
    pub projects: Vec<u64>,
    pub sprint: SprintFilter,
    pub pairs: Vec<SprintPair>,
    pub ownership: QueueOwnership,
    pub author: Option<u64>,
    pub phase: QueuePhase,
    pub hide_reviewed: bool,
    pub hide_in_progress: bool,
    pub search: String,
    pub order: QueueOrder,
}

impl QueueFilter {
    pub fn all_open() -> Self {
        Self {
            sprint: SprintFilter::Any,
            ownership: QueueOwnership::All,
            phase: QueuePhase::AllOpen,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueueSortKey {
    pub group: i64,
    pub time: i64,
    pub label: String,
    pub digits: i64,
    pub number: String,
    pub id: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QueueFacets {
    pub boards: Vec<QueueFacet>,
    pub projects: Vec<QueueFacet>,
    pub sprints: Vec<(SprintPair, String)>,
    pub authors: Vec<QueueFacet>,
    pub hide_reviewed: u64,
    pub hide_in_progress: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueueFacet {
    pub id: u64,
    pub label: String,
}

/// The queue page's cursor: where the page ended, under which filter.
#[derive(Deserialize, Serialize)]
struct Position {
    context: Context,
    filter: [u8; 32],
    key: (i64, i64, String, i64, String, String),
}

/// A page's context as a page cursor carries it.
#[derive(Serialize, Deserialize)]
pub struct Context {
    generation: u64,
    authority: [u8; 32],
    limit: u16,
    projection: Option<i64>,
}

impl From<PageContext> for Context {
    fn from(context: PageContext) -> Self {
        Self {
            generation: context.generation.get(),
            authority: context.authority,
            limit: context.limit,
            projection: context.projection,
        }
    }
}

impl TryFrom<Context> for PageContext {
    type Error = Error;

    fn try_from(context: Context) -> Result<Self, Error> {
        Ok(Self {
            generation: context
                .generation
                .try_into()
                .map_err(|_| Error::CursorExpired)?,
            authority: context.authority,
            limit: context.limit,
            projection: context.projection,
        })
    }
}

impl Queue<'_> {
    /// The queue page under `query`, after the position `cursor` holds.
    pub async fn list(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        query: QueueFilter,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<dto::QueuePageResponse, Error> {
        let filter = signature(&(
            query.empty_scope,
            &query.boards,
            &query.projects,
            query.sprint as u8,
            query
                .pairs
                .iter()
                .map(|pair| (pair.board, pair.sprint))
                .collect::<Vec<_>>(),
            query.ownership as u8,
            query.author,
            query.phase as u8,
            query.hide_reviewed,
            query.hide_in_progress,
            &query.search,
            query.order as u8,
        ))?;
        let core = self.core;
        let after = cursor
            .map(|cursor| {
                let pos: Position = core.decode_cursor(CURSOR, cursor)?;
                if pos.filter != filter {
                    return Err(Error::CursorExpired);
                }
                let (group, time, label, digits, number, id) = pos.key;
                Ok(QueuePosition {
                    context: pos.context.try_into()?,
                    key: QueueSortKey {
                        group,
                        time,
                        label,
                        digits,
                        number,
                        id,
                    },
                })
            })
            .transpose()?;
        let page = core.read_queue(actor, query, after, limit).await?;
        let active = sources.current().await?;
        if active.revision != page.value.settings_revision {
            return Err(Error::StaleRevision);
        }
        let next = page
            .value
            .next
            .map(|pos| {
                let key = pos.key;
                let token = core.encode_cursor(
                    CURSOR,
                    &Position {
                        context: pos.context.into(),
                        filter,
                        key: (
                            key.group, key.time, key.label, key.digits, key.number, key.id,
                        ),
                    },
                )?;
                PageCursor::new(&token).map_err(|_| Error::Internal)
            })
            .transpose()?;
        let items = page
            .value
            .items
            .into_iter()
            .map(|item| match item {
                QueueListItem::Review(item) => {
                    project_review(&item).map(|row| dto::QueueRow::Mr(Box::new(row)))
                }
                QueueListItem::Unmatched(item) => {
                    Ok(dto::QueueRow::UnmatchedTicket(dto::UnmatchedTicket {
                        key: item.ticket.key.clone(),
                        title: item.ticket.title,
                        status: item.status,
                        priority: item.priority,
                        assignee: item.assignee,
                    }))
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let facets = page.value.facets;
        let sprints = facets
            .sprints
            .into_iter()
            .map(|(pair, label)| {
                Ok(dto::SprintFacet {
                    board_id: upstream(pair.board)?,
                    id: upstream(pair.sprint)?,
                    label,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(Success {
            data: dto::QueuePage {
                page: Page::new(items, next).ok_or(Error::Internal)?,
                total_rows: SafeCount::new(page.value.total).ok_or(Error::Internal)?,
                total_mrs: SafeCount::new(page.value.total_mrs).ok_or(Error::Internal)?,
                facets: dto::QueueFacets {
                    boards: labels(facets.boards)?,
                    projects: labels(facets.projects)?,
                    authors: labels(facets.authors)?,
                    sprints,
                    hide_reviewed: SafeCount::new(facets.hide_reviewed).ok_or(Error::Internal)?,
                    hide_in_progress: SafeCount::new(facets.hide_in_progress)
                        .ok_or(Error::Internal)?,
                },
                sync: queue_sync(&active, page.value.sync),
                settings_revision: page.value.settings_revision,
            },
            cursor: page.cursor,
        })
    }
}

/// One listed review as the queue, run and archive pages and the agent tools reply with it.
pub fn project_review(item: &QueueItem) -> Result<dto::MergeRequestRow, Error> {
    let source = &item.source;
    let mr_state = source.state;
    let signals = &item.signals;
    let (run_stage, reason_kind) = match signals
        .stage_reason
        .as_deref()
        .and_then(|value| value.split_once('/'))
    {
        Some((stage, reason)) => {
            let stage = match stage {
                "archived" => dto::RunStage::Archived,
                "working" => dto::RunStage::Working,
                "waiting" => dto::RunStage::Waiting,
                "needs_input" => dto::RunStage::NeedsInput,
                _ => return Err(Error::Internal),
            };
            let reason = reason
                .parse::<dto::StageReason>()
                .map_err(|_| Error::Internal)?;
            (Some(stage), Some(reason))
        }
        None => (None, None),
    };
    Ok(dto::MergeRequestRow {
        review_id: item.review_id.clone(),
        project_id: source.identity.project_id(),
        project_path: source.project_path.clone(),
        iid: source.identity.iid(),
        title: source.title.clone(),
        tickets: item
            .tickets
            .iter()
            .map(|ticket| {
                Ok(dto::CompactTicket {
                    key: ticket.key.clone(),
                    title: ticket.title.clone(),
                })
            })
            .collect::<Result<_, Error>>()?,
        author: source
            .author
            .as_ref()
            .map(|author| {
                Ok::<_, Error>(dto::NamedUpstreamId {
                    id: UpstreamIdDto::try_from(author.id).map_err(|_| Error::Internal)?,
                    label: author.username.clone(),
                })
            })
            .transpose()?,
        source_sha: source.head_sha.clone(),
        mr_state,
        queue_state: match signals.queue_state.as_str() {
            "archive" => dto::QueueStatus::Archive,
            "needs_review" => dto::QueueStatus::NeedsReview,
            "followup" => dto::QueueStatus::Followup,
            "reviewed" => dto::QueueStatus::Reviewed,
            "waiting_author" => dto::QueueStatus::WaitingAuthor,
            _ => return Err(Error::Internal),
        },
        updated_at: Timestamp::from_unix_milliseconds(source.updated_at_ms)
            .ok_or(Error::Internal)?,
        draft: source.draft,
        own: signals.own,
        our_comments: SafeCount::new(signals.our_comments).ok_or(Error::Internal)?,
        unread_replies: SafeCount::new(signals.unread_replies).ok_or(Error::Internal)?,
        personal_approval: signals.personal_approval,
        registered_lead_count: SafeCount::new(item.registered_lead_count).ok_or(Error::Internal)?,
        run_stage,
        reason_kind,
        has_agent_questions: signals.has_questions,
        focused_run_id: signals.run.clone(),
        focus_session_key: signals.focus.clone(),
        focused_provider: signals.focused_provider.map(provider),
        focused_activity: signals.focused_activity.map(|phase| match phase {
            HostPhase::Idle => dto::FocusedActivity::Idle,
            HostPhase::Working => dto::FocusedActivity::Working,
            HostPhase::Blocked => dto::FocusedActivity::Blocked,
            HostPhase::Failed => dto::FocusedActivity::Failed,
        }),
        registered_providers: signals
            .registered_providers
            .iter()
            .copied()
            .map(provider)
            .collect(),
        unread_non_reply_count: SafeCount::new(signals.unread_non_reply_count)
            .ok_or(Error::Internal)?,
        current_disposition: item
            .decision
            .disposition
            .filter(|_| item.decision.reviewed_sha.as_ref() == Some(&source.head_sha)),
        focused_lead_name: signals.focused_lead_name.clone(),
        focused_launch: signals
            .focused_launch
            .as_ref()
            .map(|launch| dto::FocusedLaunch {
                observed_model: launch.observed_model.clone(),
                observed_effort: launch.observed_effort.clone(),
                requested_model: launch.requested_model.clone(),
                requested_effort: launch.requested_effort.clone(),
            }),
        focused_report_reviewed_sha: signals.focused_report_reviewed_sha.clone(),
        full_mr_reviewed_sha: signals.full_mr_reviewed_sha.clone(),
        coverage: match signals.coverage.as_deref() {
            Some("full_mr") => Some(Coverage::FullMr),
            Some("selected_threads") => Some(Coverage::SelectedThreads),
            None => None,
            _ => return Err(Error::Internal),
        },
        last_activity_at: signals
            .run
            .as_ref()
            .and_then(|_| Timestamp::from_unix_milliseconds(signals.last_activity_ms)),
    })
}

/// The wire form of an agent's kind.
pub fn provider(value: HostProvider) -> HostProviderDto {
    match value {
        HostProvider::Codex => HostProviderDto::Codex,
        HostProvider::Claude => HostProviderDto::Claude,
    }
}

pub(super) fn queue(
    db: &Connection,
    actor: Actor,
    filter: QueueFilter,
    after: Option<QueuePosition>,
    limit: u16,
) -> Result<QueuePage, Error> {
    if filter.boards.len() > MAX_CONFIGURED_BOARDS
        || filter.projects.len() > MAX_CONFIGURED_REPOSITORIES
        || filter.pairs.len() > 32
        || filter.search.chars().count() > 200
    {
        return Err(Error::InvalidRequest);
    }
    let access = scope(db, &actor)?;
    let (scope_code, scope_id) = read_scope(&access);
    let projection = projection::projection(db)?;
    let context = make_context(
        db,
        &actor,
        limit,
        after.as_ref().map(|row| &row.context),
        Some(projection),
    )?;
    let boards = serde_json::to_string(&filter.boards).map_err(|_| Error::Internal)?;
    let projects = serde_json::to_string(&filter.projects).map_err(|_| Error::Internal)?;
    let sprint_pairs = filter
        .pairs
        .iter()
        .map(|pair| [pair.board, pair.sprint])
        .collect::<Vec<_>>();
    let pairs = serde_json::to_string(&sprint_pairs).map_err(|_| Error::Internal)?;
    let default_scope = filter.boards.is_empty();
    let author = filter
        .author
        .map(i64::try_from)
        .transpose()
        .map_err(|_| Error::InvalidRequest)?;
    let search = filter.search.to_lowercase();
    let sprint = match filter.sprint {
        SprintFilter::Active => "active",
        SprintFilter::Any => "any",
        SprintFilter::None => "none",
        SprintFilter::Selected => "selected",
    };
    let owner = match filter.ownership {
        QueueOwnership::All => "all",
        QueueOwnership::Mine => "mine",
        QueueOwnership::Others => "others",
    };
    let phase = match filter.phase {
        QueuePhase::AllOpen => "all_open",
        QueuePhase::NeedsReview => "needs_review",
        QueuePhase::Followup => "followup",
        QueuePhase::WaitingAuthor => "waiting_author",
        QueuePhase::Reviewed => "reviewed",
        QueuePhase::Archive => "archive",
    };
    let order = match filter.order {
        QueueOrder::Recent => "recent",
        QueueOrder::Oldest => "oldest",
        QueueOrder::Author => "author",
        QueueOrder::Ticket => "ticket",
    };
    let shape = include_str!("list.sql")
        .replace(
            "__SCOPE__",
            &SCOPE_PREDICATE
                .replace("?1", ":scope_code")
                .replace("?2", ":scope_id"),
        )
        .replace("__MR_SEARCH__", MR_SEARCH);
    let shared = named_params! {
        ":scope_code":scope_code,":scope_id":scope_id,":boards":boards,":projects":projects,
        ":pairs":pairs,":default_scope":default_scope,":empty_scope":filter.empty_scope,
        ":sprint":sprint,":search":search,":owner":owner,":author":author,":phase":phase,
        ":order":order,":hide_reviewed":filter.hide_reviewed,":hide_in_progress":filter.hide_in_progress,
    };
    let (total, total_mrs, hide_reviewed, hide_in_progress) = db
        .prepare_cached(&format!(
        "{shape} SELECT (SELECT count(*) FROM visible),(SELECT count(*) FROM visible WHERE kind=0),
           (SELECT count(*) FROM candidates WHERE hide_reviewed=1),
           (SELECT count(*) FROM candidates WHERE hide_in_progress=1)"
    ))?
        .query_row(shared, |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
    let facets = read_facets(
        db,
        &shape,
        shared,
        positive(hide_reviewed)?,
        positive(hide_in_progress)?,
    )?;
    let first = QueueSortKey {
        group: -1,
        time: 0,
        label: String::new(),
        digits: 0,
        number: String::new(),
        id: String::new(),
    };
    let key = after.as_ref().map_or(&first, |row| &row.key);
    let wanted = limit + 1;
    let page = named_params! {
        ":group":key.group,":time":key.time,":label":key.label,":digits":key.digits,
        ":number":key.number,":id":key.id,":limit":wanted,
    };
    let mut args = shared.to_vec();
    args.extend_from_slice(page);
    let mut statement=db.prepare_cached(&format!(
        "{shape}, page AS (
           SELECT * FROM visible WHERE (sort_group,sort_time,sort_label,sort_digits,sort_number,id)
                                    > (:group,:time,:label,:digits,:number,:id)
           ORDER BY sort_group,sort_time,sort_label,sort_digits,sort_number,id LIMIT :limit)
         SELECT {ITEM_COLUMNS},p.kind,p.sort_group,p.sort_time,p.sort_label,p.sort_digits,p.sort_number,p.id,
                i.title,i.status,i.assignee,i.priority
         FROM page p LEFT JOIN reviews r ON p.kind=0 AND r.review_id=p.id
         LEFT JOIN review_decisions d ON d.review_id=r.review_id
         LEFT JOIN queue_projection f ON f.review_id=r.review_id
         LEFT JOIN scoped_issues i ON p.kind=1 AND (i.board_id,i.ticket_key)=(p.board_id,p.id)
         ORDER BY p.sort_group,p.sort_time,p.sort_label,p.sort_digits,p.sort_number,p.id"
    ))?;
    let mut rows = statement.query(args.as_slice())?;
    let mut items = Vec::new();
    let mut next_key = None;
    let mut more = false;
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            more = true;
            break;
        }
        let id: String = row.get(36)?;
        let kind: i64 = row.get(30)?;
        let item = if kind == 0 {
            QueueListItem::Review(Box::new(queue_item(row)?))
        } else {
            QueueListItem::Unmatched(UnmatchedTicket {
                ticket: CompactTicket {
                    key: parse(&id)?,
                    title: row.get(37)?,
                },
                status: row.get(38)?,
                assignee: row.get(39)?,
                priority: row.get(40)?,
            })
        };
        next_key = Some(QueueSortKey {
            group: row.get(31)?,
            time: row.get(32)?,
            label: row.get(33)?,
            digits: row.get(34)?,
            number: row.get(35)?,
            id,
        });
        items.push(item);
    }
    drop(rows);
    super::focus::hydrate(
        db,
        items.iter_mut().filter_map(|item| match item {
            QueueListItem::Review(review) => Some(review.as_mut()),
            QueueListItem::Unmatched(_) => None,
        }),
    )?;
    let revision = settings::revision(db)?;
    Ok(QueuePage {
        items,
        next: next_key
            .filter(|_| more)
            .map(|key| QueuePosition { context, key }),
        total: positive(total)?,
        total_mrs: positive(total_mrs)?,
        facets,
        settings_revision: revision,
        sync: read_sync(db, revision)?,
    })
}

pub(super) fn queue_item(row: &Row<'_>) -> Result<QueueItem, Error> {
    let tickets = serde_json::from_str::<Vec<(String, String)>>(text(row, 14)?)
        .map_err(|_| Error::Internal)?
        .into_iter()
        .map(|(key, title)| {
            Ok(CompactTicket {
                key: parse(&key)?,
                title,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(QueueItem {
        review_id: parse(text(row, 0)?)?,
        source: ReviewSource {
            identity: row_identity(row, 1)?,
            project_path: row.get(4)?,
            title: row.get(5)?,
            head_sha: parse(text(row, 6)?)?,
            state: parsed(row, 7)?,
            updated_at_ms: row.get(8)?,
            author: super::reviews::read_author(row, 15)?,
            draft: row.get(17)?,
        },
        tickets,
        registered_lead_count: u64::try_from(row.get::<_, i64>(9)?).map_err(|_| Error::Internal)?,
        decision: decisions::decode(row, 10)?,
        signals: ReviewSignals {
            own: row.get(18)?,
            personal_approval: row.get(19)?,
            our_comments: u64::try_from(row.get::<_, i64>(20)?).map_err(|_| Error::Internal)?,
            unread_replies: u64::try_from(row.get::<_, i64>(21)?).map_err(|_| Error::Internal)?,
            has_questions: row.get(22)?,
            stage_reason: row.get(23)?,
            queue_state: row.get(24)?,
            run: parsed_optional(row, 25)?,
            focus: parsed_optional(row, 26)?,
            focused_provider: None,
            focused_lead_name: None,
            focused_activity: None,
            registered_providers: Vec::new(),
            unread_non_reply_count: 0,
            focused_launch: None,
            focused_report_reviewed_sha: None,
            full_mr_reviewed_sha: parsed_optional(row, 27)?,
            coverage: row.get(28)?,
            last_activity_ms: row.get(29)?,
        },
    })
}

fn read_facets(
    db: &Connection,
    shape: &str,
    args: &[(&str, &dyn ToSql)],
    hide_reviewed: u64,
    hide_in_progress: u64,
) -> Result<QueueFacets, Error> {
    let boards = facets(
        db,
        "SELECT board_id,label FROM settings_boards WHERE enabled=1 ORDER BY label,board_id",
        &[],
    )?;
    let projects=facets(db,"SELECT p.project_id,coalesce(s.path,
        (SELECT r.project_path FROM reviews r WHERE (r.origin,r.project_id)=(p.origin,p.project_id) LIMIT 1),
        CAST(p.project_id AS TEXT))
        FROM settings_projects p LEFT JOIN settings_repositories s USING(project_id)
        ORDER BY 2,p.project_id",&[])?;
    let authors=facets(db,&format!("{shape} SELECT author_id,min(author_username)
        FROM base WHERE author_id IS NOT NULL GROUP BY author_id ORDER BY reviewq_fold(min(author_username)),author_id"),args)?;
    let mut query = db.prepare_cached(
        "SELECT s.board_id,s.sprint_id,s.label FROM (
           SELECT board_id,sprint_id,label FROM scoped_sprints
           UNION ALL SELECT l.board_id,l.sprint_id,l.label FROM loaded_sprints l WHERE NOT EXISTS (
             SELECT 1 FROM scoped_sprints s WHERE (s.board_id,s.sprint_id)=(l.board_id,l.sprint_id))
         ) s JOIN settings_boards b USING(board_id)
         WHERE b.enabled=1 ORDER BY b.label,s.label,s.board_id,s.sprint_id",
    )?;
    let mut rows = query.query([])?;
    let mut sprints = Vec::new();
    while let Some(row) = rows.next()? {
        let pair = SprintPair {
            board: positive(row.get(0)?)?,
            sprint: positive(row.get(1)?)?,
        };
        sprints.push((pair, row.get(2)?));
    }
    Ok(QueueFacets {
        boards,
        projects,
        sprints,
        authors,
        hide_reviewed,
        hide_in_progress,
    })
}

fn facets(
    db: &Connection,
    sql: &str,
    args: &[(&str, &dyn ToSql)],
) -> Result<Vec<QueueFacet>, Error> {
    let mut query = db.prepare_cached(sql)?;
    let mut rows = query.query(args)?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        values.push(QueueFacet {
            id: positive(row.get(0)?)?,
            label: text(row, 1)?.to_owned(),
        });
    }
    Ok(values)
}

fn labels(values: Vec<QueueFacet>) -> Result<Vec<dto::NamedUpstreamId>, Error> {
    values
        .into_iter()
        .map(|item| {
            Ok(dto::NamedUpstreamId {
                id: upstream(item.id)?,
                label: item.label,
            })
        })
        .collect()
}

fn upstream(value: u64) -> Result<UpstreamIdDto, Error> {
    UpstreamIdDto::try_from(value).map_err(|_| Error::Internal)
}

fn positive(value: i64) -> Result<u64, Error> {
    value.try_into().map_err(|_| Error::Internal)
}
