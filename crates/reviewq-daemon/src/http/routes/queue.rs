//! The queue's routes: the queue and runs lists, the archive, sprints, the refresh, tracking
//! and tickets, and the review and run pages.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use reviewq_core::Core;
use reviewq_core::Error;
use reviewq_core::decisions::{project, project_attention};
use reviewq_core::events::Snapshot;
use reviewq_core::providers::git_hosting::provider::GitHostingIdKind;
use reviewq_core::providers::ids::ProviderIds;
use reviewq_core::providers::issue_trackers::provider::IssueTrackerIdKind;
use reviewq_core::queue::{
    ArchiveFilter, Context, MAX_QUEUE_PAGE, QueueFilter, QueueOrder, QueueOwnership, QueuePhase,
    RunCardsFilter, RunPosition, SprintFilter, SprintPair, TicketQuery, TicketReply,
    project_review, provider,
};
use reviewq_core::settings::provider_ids;
use reviewq_core::settings::workspace::{MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES};
use reviewq_protocol::api::queue::{
    self as dto, ReviewOverview, ReviewOverviewResponse, ReviewSelection, ReviewSelectionResponse,
    RunSummary,
};
use reviewq_protocol::api::sessions::RunDetailResponse;
use reviewq_protocol::ids::{PageCursor, ReviewId, TicketKey};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use serde::{Deserialize, Serialize};

use crate::http::ApiState;
use crate::http::auth::signed;
use crate::http::error::ApiError;
use crate::http::extract::{
    ApiJson, ApiPath as Path, ApiQuery as Query, BrowserRead, BrowserWrite,
};
use crate::http::reply::{count, parse, success};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SelectionQuery {
    review_id: String,
    run_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PagePosition {
    Review {
        context: Context,
        review_id: String,
        started_at_ms: i64,
        run_id: String,
    },
}

impl PageQuery {
    fn limit(&self) -> Result<u16, Error> {
        let limit = self.limit.unwrap_or(50);
        (1..=MAX_QUEUE_PAGE)
            .contains(&limit)
            .then_some(limit)
            .ok_or(Error::InvalidRequest)
    }

    fn position(&self, core: &Core) -> Result<Option<PagePosition>, Error> {
        self.cursor
            .as_deref()
            .map(|value| decode_page(core, value))
            .transpose()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RunQuery {
    stage: Option<dto::RunStage>,
    reason_kind: Option<String>,
    has_agent_questions: Option<bool>,
    q: Option<String>,
    limit: Option<u16>,
    cursor: Option<String>,
}

pub(crate) async fn overview(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<ReviewOverviewResponse>, ApiError> {
    let id: ReviewId = parse(&review_id)?;
    let limit = query.limit()?;
    let core = &entry.core;
    let after = match query.position(core)? {
        None => None,
        Some(PagePosition::Review {
            context,
            review_id,
            started_at_ms,
            run_id,
        }) => Some(RunPosition {
            context: context.try_into()?,
            review_id: parse(&review_id)?,
            started_at_ms,
            run_id: parse(&run_id)?,
        }),
    };
    let Snapshot { value, cursor } = entry
        .core
        .queue()
        .read_review(actor.clone(), id.clone(), after, limit)
        .await?;
    let runs = value
        .runs
        .iter()
        .map(|row| {
            Ok(RunSummary {
                run_id: row.run_id.clone(),
                lead_session_key: row.lead_session_key.clone(),
                provider: provider(row.provider),
                started_at: Timestamp::from_unix_milliseconds(row.started_at_ms),
                lead_name: row.lead_name.clone(),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let next = value
        .next_run
        .map(|pos| {
            encode_page(
                core,
                PagePosition::Review {
                    context: pos.context.into(),
                    review_id: pos.review_id.to_string(),
                    started_at_ms: pos.started_at_ms,
                    run_id: pos.run_id.to_string(),
                },
            )
        })
        .transpose()?;
    let attention = project_attention(&value.frontier)?;
    let checkpoint =
        core.decisions()
            .remember_checkpoint(actor, id, value.settings_revision, value.frontier)?;
    let data = ReviewOverview {
        review: project_review(&value.item)?,
        our_discussions: value
            .our_discussions
            .map(|value| {
                Ok::<_, Error>(reviewq_protocol::api::queue::DiscussionCounts {
                    total: count(u64::from(value.total))?,
                    open: value.open.map(|n| count(u64::from(n))).transpose()?,
                })
            })
            .transpose()?,
        web_url: value.item.source.web_url()?,
        decision_revision: value.item.decision.revision,
        decision: Some(project(&value.item.decision)?),
        attention: Some(attention),
        settings_revision: value.settings_revision,
        checkpoint_id: Some(checkpoint),
        runs: Page::new(runs, next).ok_or(Error::Internal)?,
    };
    Ok(Json(success(data, cursor)?))
}

pub(crate) async fn run(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(run_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<RunDetailResponse>, ApiError> {
    let run = parse(&run_id)?;
    let limit = query.limit()?;
    let Snapshot { value, cursor } = entry
        .core
        .sessions()
        .run_detail(actor, run, query.cursor.as_deref(), limit)
        .await?;
    Ok(Json(success(value, cursor)?))
}

pub(crate) async fn resolve(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Query(query): Query<SelectionQuery>,
) -> Result<Json<ReviewSelectionResponse>, ApiError> {
    let review_id = parse(&query.review_id)?;
    let run_id = query.run_id.as_deref().map(parse).transpose()?;
    let Snapshot { value, cursor } = entry
        .core
        .sessions()
        .resolve_selection(actor, review_id, run_id)
        .await?;
    let review_id = value.review_id().clone();
    let data = if let Some(lead) = value.lead() {
        ReviewSelection::WithLead {
            review_id,
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
        }
    } else {
        ReviewSelection::WithoutLead {
            review_id,
            run_id: (),
            lead_session_key: (),
        }
    };
    Ok(Json(success(data, cursor)?))
}

pub(crate) async fn sync(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
) -> Result<Json<Success<dto::QueueSync>>, ApiError> {
    let state = entry.core.queue().sync(actor).await?;
    Ok(Json(Success {
        data: state.value,
        cursor: state.cursor,
    }))
}

pub(crate) async fn start_refresh(
    State(entry): State<Arc<ApiState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    respond(
        &entry,
        &uri,
        &headers,
        "POST",
        StatusCode::ACCEPTED,
        entry.core.queue().refresh(),
    )
    .await
}

pub(crate) async fn refresh_status(
    State(entry): State<Arc<ApiState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    respond(&entry, &uri, &headers, "GET", StatusCode::OK, async {
        entry.core.queue().refresh_receipt(parse(&id)?).await
    })
    .await
}

async fn respond(
    entry: &ApiState,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    method: &'static str,
    status: StatusCode,
    value: impl std::future::Future<Output = Result<dto::RefreshResponse, Error>>,
) -> Result<Response, ApiError> {
    if headers.contains_key("x-reviewq-control") {
        let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
        let proof = entry.auth.control(method, target, headers, b"")?;
        return signed(entry, &proof, status, value.await);
    }
    entry.auth.browser_actor(headers, method == "POST")?;
    Ok((status, Json(value.await?)).into_response())
}

pub(crate) async fn track(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::tracking::TrackReviewRequest>,
) -> Result<Json<dto::tracking::TrackReviewResponse>, ApiError> {
    Ok(Json(entry.core.queue().track(actor, request).await?))
}

pub(crate) async fn ticket(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(raw_key): Path<String>,
    Query(query): Query<TicketQuery>,
) -> Result<Response, ApiError> {
    let key: TicketKey = parse(&raw_key.to_ascii_uppercase())?;
    let reply = entry.core.queue().ticket(actor, key, query).await?;
    Ok(match reply {
        TicketReply::Detail(body) => Json(body).into_response(),
        TicketReply::Comments(body) => Json(body).into_response(),
    })
}

pub(crate) async fn runs(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Query(query): Query<RunQuery>,
) -> Result<Json<dto::runs::RunCardsResponse>, ApiError> {
    let filter = RunCardsFilter {
        stage: query.stage,
        reason: query.reason_kind,
        has_questions: query.has_agent_questions,
        search: query.q.unwrap_or_default(),
    };
    Ok(Json(
        entry
            .core
            .queue()
            .runs(
                actor,
                filter,
                query.limit.unwrap_or(50),
                query.cursor.as_deref(),
            )
            .await?,
    ))
}

pub(crate) async fn archive(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<dto::archive::ArchivePageResponse>, ApiError> {
    let (query, limit, cursor) =
        parse_archive_query(provider_ids(&entry.core)?, uri.query().unwrap_or_default())?;
    Ok(Json(
        entry
            .core
            .queue()
            .archive(actor, query, limit, cursor.as_deref())
            .await?,
    ))
}

fn parse_archive_query(
    ids: ProviderIds<'_>,
    raw: &str,
) -> Result<(ArchiveFilter, u16, Option<String>), Error> {
    if raw.len() > 8192 {
        return Err(Error::InvalidRequest);
    }
    let mut query = ArchiveFilter {
        search: String::new(),
        from: None,
        until: None,
        pairs: Vec::new(),
    };
    let mut limit = 50;
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        if name != "sprintPair" && !seen.insert(name.to_string()) {
            return Err(Error::InvalidRequest);
        }
        match name.as_ref() {
            "q" if value.chars().count() <= 200 => query.search = value.to_lowercase(),
            "fromInclusive" => {
                query.from = Some(parse_archive_bound(&value).ok_or(Error::InvalidRequest)?)
            }
            "untilExclusive" => {
                query.until = Some(parse_archive_bound(&value).ok_or(Error::InvalidRequest)?)
            }
            "sprintPair" if query.pairs.len() < 32 => query.pairs.push(pair(ids, &value)?),
            "limit" => limit = value.parse().map_err(|_| Error::InvalidRequest)?,
            "cursor" => cursor = Some(value.to_string()),
            _ => return Err(Error::InvalidRequest),
        }
    }
    if !(1..=MAX_QUEUE_PAGE).contains(&limit)
        || matches!((query.from,query.until),(Some(a),Some(b)) if a>=b)
    {
        return Err(Error::InvalidRequest);
    }
    query.pairs.sort_unstable();
    query.pairs.dedup();
    Ok((query, limit, cursor))
}

/// Compares a caller's timestamp with evidence stored at millisecond precision.
fn parse_archive_bound(value: &str) -> Option<i64> {
    let timestamp = value.parse::<jiff::Timestamp>().ok()?;
    let millis = timestamp.as_millisecond();
    if jiff::Timestamp::from_millisecond(millis).ok()? == timestamp {
        Some(millis)
    } else {
        None
    }
}

pub(crate) async fn queue(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<dto::QueuePageResponse>, ApiError> {
    let (query, limit, cursor) =
        parse_queue_query(provider_ids(&entry.core)?, uri.query().unwrap_or_default())?;
    Ok(Json(
        entry
            .core
            .queue()
            .list(actor, query, limit, cursor.as_deref())
            .await?,
    ))
}

fn parse_queue_query(
    ids: ProviderIds<'_>,
    raw: &str,
) -> Result<(QueueFilter, u16, Option<String>), Error> {
    // Permit every configured ID, the encoded search and a full-length page cursor together.
    if raw.len() > 24 * 1024 {
        return Err(Error::InvalidRequest);
    }
    let mut filter = QueueFilter::default();
    let mut limit = 50;
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    for (field, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        let value = value.as_ref();
        if !matches!(field.as_ref(), "boardId" | "projectId" | "sprintPair")
            && !seen.insert(field.to_string())
        {
            return Err(Error::InvalidRequest);
        }
        match field.as_ref() {
            "boardId" if filter.boards.len() < MAX_CONFIGURED_BOARDS => filter
                .boards
                .push(tracker_id(ids, IssueTrackerIdKind::Board, value)?),
            "projectId" if filter.projects.len() < MAX_CONFIGURED_REPOSITORIES => filter
                .projects
                .push(hosting_id(ids, GitHostingIdKind::Project, value)?),
            "sprintPair" if filter.pairs.len() < 32 => filter.pairs.push(pair(ids, value)?),
            "scope" if value == "none" => filter.empty_scope = true,
            "sprint" => {
                filter.sprint = match value {
                    "any" => SprintFilter::Any,
                    "active" => SprintFilter::Active,
                    "none" => SprintFilter::None,
                    "selected" => SprintFilter::Selected,
                    _ => return Err(Error::InvalidRequest),
                }
            }
            "ownership" => {
                filter.ownership = match value {
                    "all" => QueueOwnership::All,
                    "others" => QueueOwnership::Others,
                    "mine" => QueueOwnership::Mine,
                    _ => return Err(Error::InvalidRequest),
                }
            }
            "state" => {
                filter.phase = match value {
                    "all_open" => QueuePhase::AllOpen,
                    "needs_review" => QueuePhase::NeedsReview,
                    "followup" => QueuePhase::Followup,
                    "waiting_author" => QueuePhase::WaitingAuthor,
                    "reviewed" => QueuePhase::Reviewed,
                    "archive" => QueuePhase::Archive,
                    _ => return Err(Error::InvalidRequest),
                }
            }
            "sort" => {
                filter.order = match value {
                    "recent" => QueueOrder::Recent,
                    "oldest" => QueueOrder::Oldest,
                    "author" => QueueOrder::Author,
                    "ticket" => QueueOrder::Ticket,
                    _ => return Err(Error::InvalidRequest),
                }
            }
            "authorId" => filter.author = Some(hosting_id(ids, GitHostingIdKind::User, value)?),
            "hideReviewed" => {
                filter.hide_reviewed = value.parse().map_err(|_| Error::InvalidRequest)?
            }
            "hideInProgress" => {
                filter.hide_in_progress = value.parse().map_err(|_| Error::InvalidRequest)?
            }
            "q" if value.chars().count() <= 200 => filter.search = value.to_lowercase(),
            "limit" => limit = value.parse().map_err(|_| Error::InvalidRequest)?,
            "cursor" => cursor = Some(value.to_owned()),
            _ => return Err(Error::InvalidRequest),
        }
    }
    if !filter.pairs.is_empty() && !seen.contains("sprint") {
        filter.sprint = SprintFilter::Selected;
    }
    if !(1..=MAX_QUEUE_PAGE).contains(&limit)
        || (filter.sprint == SprintFilter::Selected) != !filter.pairs.is_empty()
    {
        return Err(Error::InvalidRequest);
    }
    filter.boards.sort_unstable();
    filter.boards.dedup();
    filter.projects.sort_unstable();
    filter.projects.dedup();
    filter.pairs.sort_unstable();
    filter.pairs.dedup();
    Ok((filter, limit, cursor))
}

fn pair(ids: ProviderIds<'_>, value: &str) -> Result<SprintPair, Error> {
    let (board, sprint) = value.split_once(':').ok_or(Error::InvalidRequest)?;
    Ok(SprintPair {
        board: tracker_id(ids, IssueTrackerIdKind::Board, board)?,
        sprint: tracker_id(ids, IssueTrackerIdKind::Sprint, sprint)?,
    })
}

/// `value` as an issue tracker ID of `kind`; `InvalidRequest` unless the tracker writes it
/// exactly so.
fn tracker_id<T: FromStr>(
    ids: ProviderIds<'_>,
    kind: IssueTrackerIdKind,
    value: &str,
) -> Result<T, Error> {
    ids.exact_tracker(kind, value)?;
    value.parse().map_err(|_| Error::InvalidRequest)
}

/// `value` as a Git hosting ID of `kind`; `InvalidRequest` unless the host writes it exactly
/// so.
fn hosting_id<T: FromStr>(
    ids: ProviderIds<'_>,
    kind: GitHostingIdKind,
    value: &str,
) -> Result<T, Error> {
    ids.exact_hosting(kind, value)?;
    value.parse().map_err(|_| Error::InvalidRequest)
}

pub(crate) async fn load_sprints(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(query): ApiJson<dto::sprints::LoadSprintsRequest>,
) -> Result<Json<dto::sprints::LoadSprintsResponse>, ApiError> {
    Ok(Json(entry.core.queue().load_sprints(actor, query).await?))
}

fn encode_page(core: &Core, position: PagePosition) -> Result<PageCursor, Error> {
    PageCursor::new(&core.encode_cursor(b"reviewq-page-v1", &position)?)
        .map_err(|_| Error::Internal)
}

fn decode_page(core: &Core, value: &str) -> Result<PagePosition, Error> {
    core.decode_cursor(b"reviewq-page-v1", value)
}

#[cfg(test)]
mod tests;
