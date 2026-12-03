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
    Context, MAX_QUEUE_PAGE, RunPosition, TicketQuery, TicketReply, project_review,
};
use reviewq_core::settings::provider_ids;
use reviewq_core::settings::workspace::{MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES};
use reviewq_protocol::api::queue::sprints::SprintPair;
use reviewq_protocol::api::queue::{
    self as dto, Ownership, QueueOrder, QueuePhase, ReviewOverview, ReviewOverviewResponse,
    ReviewSelection, ReviewSelectionResponse, RunSummary, SprintMode,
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

#[cfg(test)]
mod tests;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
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
        .overview(actor.clone(), id.clone(), after, limit)
        .await?;
    let runs = value
        .runs
        .iter()
        .map(|row| {
            Ok(RunSummary {
                run_id: row.run_id.clone(),
                lead_session_key: row.lead_session_key.clone(),
                provider: row.provider.clone(),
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
        our_discussions: value
            .our_discussions
            .map(|value| {
                Ok::<_, Error>(reviewq_protocol::api::queue::DiscussionCounts {
                    total: count(u64::from(value.total))?,
                    open: value.open.map(|n| count(u64::from(n))).transpose()?,
                })
            })
            .transpose()?,
        web_url: value.item.source.web_url(core)?,
        decision_revision: value.item.decision.revision,
        decision: Some(project(&value.item.decision)?),
        review: project_review(value.item)?,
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
    Query(request): Query<dto::runs::RunCardsRequest>,
) -> Result<Json<dto::runs::RunCardsResponse>, ApiError> {
    Ok(Json(entry.core.queue().runs(actor, request).await?))
}

pub(crate) async fn archive(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<dto::archive::ArchivePageResponse>, ApiError> {
    let request = parse_archive_query(provider_ids(&entry.core)?, uri.query().unwrap_or_default())?;
    Ok(Json(entry.core.queue().archive(actor, request).await?))
}

fn parse_archive_query(
    ids: ProviderIds<'_>,
    raw: &str,
) -> Result<dto::archive::ArchiveRequest, Error> {
    if raw.len() > 8192 {
        return Err(Error::InvalidRequest);
    }
    let mut request = dto::archive::ArchiveRequest {
        q: String::new(),
        from_inclusive_ms: None,
        until_exclusive_ms: None,
        sprint_pairs: Vec::new(),
        limit: 50,
        cursor: None,
    };
    let mut seen = BTreeSet::new();
    for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        if name != "sprintPair" && !seen.insert(name.to_string()) {
            return Err(Error::InvalidRequest);
        }
        match name.as_ref() {
            "q" if value.chars().count() <= 200 => request.q = value.into_owned(),
            "fromInclusive" => {
                request.from_inclusive_ms =
                    Some(parse_archive_bound(&value).ok_or(Error::InvalidRequest)?)
            }
            "untilExclusive" => {
                request.until_exclusive_ms =
                    Some(parse_archive_bound(&value).ok_or(Error::InvalidRequest)?)
            }
            "sprintPair" if request.sprint_pairs.len() < 32 => {
                request.sprint_pairs.push(pair(ids, &value)?)
            }
            "limit" => request.limit = value.parse().map_err(|_| Error::InvalidRequest)?,
            "cursor" => request.cursor = Some(value.into_owned()),
            _ => return Err(Error::InvalidRequest),
        }
    }
    if !(1..=MAX_QUEUE_PAGE).contains(&request.limit)
        || matches!(
            (request.from_inclusive_ms, request.until_exclusive_ms),
            (Some(a), Some(b)) if a >= b
        )
    {
        return Err(Error::InvalidRequest);
    }
    Ok(request)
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
    let request = parse_queue_query(provider_ids(&entry.core)?, uri.query().unwrap_or_default())?;
    Ok(Json(entry.core.queue().list(actor, request).await?))
}

fn parse_queue_query(ids: ProviderIds<'_>, raw: &str) -> Result<dto::QueueRequest, Error> {
    // Permit every configured ID, the encoded search and a full-length page cursor together.
    if raw.len() > 24 * 1024 {
        return Err(Error::InvalidRequest);
    }
    let mut request = dto::QueueRequest {
        empty_scope: false,
        board_ids: Vec::new(),
        project_ids: Vec::new(),
        sprint: SprintMode::Active,
        sprint_pairs: Vec::new(),
        ownership: Ownership::Others,
        author_id: None,
        state: QueuePhase::NeedsReview,
        hide_reviewed: false,
        hide_in_progress: false,
        q: String::new(),
        sort: QueueOrder::Recent,
        limit: 50,
        cursor: None,
    };
    let mut seen = BTreeSet::new();
    for (field, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        let value = value.as_ref();
        if !matches!(field.as_ref(), "boardId" | "projectId" | "sprintPair")
            && !seen.insert(field.to_string())
        {
            return Err(Error::InvalidRequest);
        }
        match field.as_ref() {
            "boardId" if request.board_ids.len() < MAX_CONFIGURED_BOARDS => request
                .board_ids
                .push(tracker_id(ids, IssueTrackerIdKind::Board, value)?),
            "projectId" if request.project_ids.len() < MAX_CONFIGURED_REPOSITORIES => request
                .project_ids
                .push(hosting_id(ids, GitHostingIdKind::Project, value)?),
            "sprintPair" if request.sprint_pairs.len() < 32 => {
                request.sprint_pairs.push(pair(ids, value)?)
            }
            "scope" if value == "none" => request.empty_scope = true,
            "sprint" => request.sprint = value.parse().map_err(|_| Error::InvalidRequest)?,
            "ownership" => request.ownership = value.parse().map_err(|_| Error::InvalidRequest)?,
            "state" => request.state = value.parse().map_err(|_| Error::InvalidRequest)?,
            "sort" => request.sort = value.parse().map_err(|_| Error::InvalidRequest)?,
            "authorId" => request.author_id = Some(hosting_id(ids, GitHostingIdKind::User, value)?),
            "hideReviewed" => {
                request.hide_reviewed = value.parse().map_err(|_| Error::InvalidRequest)?
            }
            "hideInProgress" => {
                request.hide_in_progress = value.parse().map_err(|_| Error::InvalidRequest)?
            }
            "q" if value.chars().count() <= 200 => request.q = value.to_owned(),
            "limit" => request.limit = value.parse().map_err(|_| Error::InvalidRequest)?,
            "cursor" => request.cursor = Some(value.to_owned()),
            _ => return Err(Error::InvalidRequest),
        }
    }
    if !request.sprint_pairs.is_empty() && !seen.contains("sprint") {
        request.sprint = SprintMode::Selected;
    }
    if !(1..=MAX_QUEUE_PAGE).contains(&request.limit)
        || (request.sprint == SprintMode::Selected) != !request.sprint_pairs.is_empty()
    {
        return Err(Error::InvalidRequest);
    }
    Ok(request)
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

fn pair(ids: ProviderIds<'_>, value: &str) -> Result<SprintPair, Error> {
    let (board, sprint) = value.split_once(':').ok_or(Error::InvalidRequest)?;
    Ok(SprintPair {
        board_id: tracker_id(ids, IssueTrackerIdKind::Board, board)?,
        sprint_id: tracker_id(ids, IssueTrackerIdKind::Sprint, sprint)?,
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

fn encode_page(core: &Core, position: PagePosition) -> Result<PageCursor, Error> {
    PageCursor::new(&core.encode_cursor(b"reviewq-page-v1", &position)?)
        .map_err(|_| Error::Internal)
}

fn decode_page(core: &Core, value: &str) -> Result<PagePosition, Error> {
    core.decode_cursor(b"reviewq-page-v1", value)
}
