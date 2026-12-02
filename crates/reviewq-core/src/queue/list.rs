//! The queue page: its filter, order and facets, and the columns of each listed review.

use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{GitSha, ReviewId, RunId, SessionKey, TicketKey};
use rusqlite::{Connection, Row, ToSql, named_params};

use super::refresh::{SourceSync, read_sync};
use super::reviews::{row_identity, scope};
use super::runs::{MR_SEARCH, read_scope};
use super::{PageContext, make_context, projection};
use crate::Error;
use crate::actor::Actor;
use crate::decisions::{self, Decision};
use crate::hosts::HostPhase;
use crate::hosts::identity::HostProvider;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::rows::{parse, parsed, parsed_optional, text};
use crate::settings;
use crate::settings::workspace::{MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES};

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

fn positive(value: i64) -> Result<u64, Error> {
    value.try_into().map_err(|_| Error::Internal)
}
