use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_core::access::JIRA;
use reviewq_core::error::ProblemKind;
use reviewq_core::queue::TrackReview;
use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::tickets::{TicketComment, TicketComments, TicketDetail};
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{PageCursor, TicketKey};
use reviewq_protocol::reply::Page;
use reviewq_protocol::timestamp::Timestamp;
use serde::{Deserialize, Serialize};

use super::error::{ApiBytes, ApiPath as Path, ApiQuery as Query};
use super::pages::{parse, success};
use super::{ApiError, Entry};

const COMMENTS: &[u8] = b"reviewq-jira-comments-v1";
const TICKET_SCOPE: &[u8] = b"reviewq-jira-ticket-scope-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Comments {
    limit: Option<u16>,
    cursor: Option<String>,
    scope: Option<String>,
    #[serde(default)]
    order: CommentOrder,
    #[serde(default)]
    view: TicketView,
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TicketView {
    #[default]
    Detail,
    Comments,
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CommentOrder {
    #[default]
    Newest,
    Oldest,
}

#[derive(Deserialize, Serialize)]
struct CommentPosition {
    settings: u64,
    limit: u16,
    key: String,
    issue: u64,
    offset: u32,
    previous: (i64, u64),
    order: CommentOrder,
}

#[derive(Deserialize, Serialize)]
struct TicketScope {
    settings: u64,
    key: String,
    issue: u64,
}

pub(super) async fn track(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(body): ApiBytes,
) -> Result<Json<dto::tracking::TrackReviewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::tracking::TrackReviewRequest =
        serde_json::from_slice(&body).map_err(|_| Error::InvalidRequest)?;
    let expected = request.expected_revision;
    let active = entry.source.current().await?;
    let scope = entry.store.workspace_context(actor.clone()).await?;
    if expected != active.revision || expected != scope.value.revision {
        return Err(Error::StaleRevision.into());
    }
    let source = active.reader.ok_or(Error::Unavailable)?.reviews;
    let prospective = source
        .trackable_review(scope.value.projects, request.url)
        .await?;
    let mut tickets = Vec::new();
    if !prospective.candidate_tickets.is_empty() {
        let jira = active
            .tickets
            .ok_or_else(|| Error::Provider(JIRA.problem(ProblemKind::TicketUnverified, None)))?;
        for key in prospective.candidate_tickets {
            // Text such as `UTF-8` or `SHA-256` reads like a key. A candidate Jira answers no
            // issue for, because none has that key or the saved account may not see it, is
            // not linked; one Jira could not check still stops the track.
            if let Some(ticket) = jira.issue_identity(key).await? {
                tickets.push(ticket);
            }
        }
    }
    let committed = entry
        .store
        .track(
            actor,
            TrackReview {
                settings: expected,
                before: scope.cursor,
                review: prospective.review,
                tickets,
            },
        )
        .await?;
    let id = committed.value.review.identity;
    Ok(Json(success(
        dto::tracking::TrackedReview {
            review_id: committed.value.id.clone(),
            project_id: id.project_id(),
            iid: id.iid(),
            source_sha: committed.value.review.head_sha.clone(),
        },
        committed.cursor,
    )?))
}

pub(super) async fn ticket(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(raw_key): Path<String>,
    Query(query): Query<Comments>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let key: TicketKey = parse(&raw_key.to_ascii_uppercase())?;
    let limit = query.limit.unwrap_or(20);
    if !(1..=25).contains(&limit)
        || (query.view == TicketView::Comments) != query.scope.is_some()
        || (query.view == TicketView::Detail && query.cursor.is_some())
    {
        return Err(Error::InvalidRequest.into());
    }
    let active = entry.source.current().await?;
    let allowed = entry
        .store
        .ticket_authority(actor.clone(), key.clone())
        .await?;
    if active.revision != allowed.value.settings {
        return Err(Error::StaleRevision.into());
    }
    let core = &entry.core;
    let position = query
        .cursor
        .as_deref()
        .map(|token| core.decode_cursor::<CommentPosition>(COMMENTS, token))
        .transpose()?;
    let scope = query
        .scope
        .as_deref()
        .map(|token| core.decode_cursor::<TicketScope>(TICKET_SCOPE, token))
        .transpose()?;
    let settings = active.revision.get();
    if scope
        .as_ref()
        .is_some_and(|scope| scope.settings != settings || scope.key != key.as_str())
    {
        return Err(Error::CursorExpired.into());
    }
    if position.as_ref().is_some_and(|position| {
        position.settings != settings
            || position.key != key.as_str()
            || position.limit != limit
            || position.order != query.order
            || position.offset == 0
            || scope
                .as_ref()
                .is_some_and(|scope| scope.issue != position.issue)
    }) {
        return Err(Error::CursorExpired.into());
    }
    let provider = active.tickets.ok_or(Error::Unavailable)?;
    let (offset, page_limit) = position
        .as_ref()
        .map_or((0, limit), |item| (item.offset - 1, limit + 1));
    let order = match query.order {
        CommentOrder::Newest => {
            reviewq_core::providers::issue_trackers::provider::CommentOrder::Newest
        }
        CommentOrder::Oldest => {
            reviewq_core::providers::issue_trackers::provider::CommentOrder::Oldest
        }
    };
    let (detail, mut page) = if let Some(scope) = scope {
        let page = provider
            .issue_comments(key.clone(), scope.issue, offset, page_limit, order)
            .await?;
        (None, page)
    } else {
        let opened = provider
            .issue_detail(
                key.clone(),
                allowed.value.estimate_fields.clone(),
                limit,
                order,
            )
            .await?;
        (Some(opened.detail), opened.comments)
    };
    // Read one overlapping comment from Jira to detect a shifted or exhausted boundary.
    if let Some(position) = position {
        let witness = page
            .items
            .first()
            .map(|comment| (comment.created_at_ms, comment.id));
        if position.issue != page.issue
            || witness != Some(position.previous)
            || page.items.len() == 1
        {
            provider.invalidate_issue_details(Some(&key));
            return Err(Error::CursorExpired.into());
        }
        page.items.remove(0);
    }
    let next = page
        .next_offset
        .map(|offset| {
            let previous = page.items.last().ok_or(Error::CursorExpired)?;
            let cursor = core.encode_cursor(
                COMMENTS,
                &CommentPosition {
                    settings,
                    limit,
                    key: key.to_string(),
                    issue: page.issue,
                    offset,
                    previous: (previous.created_at_ms, previous.id),
                    order: query.order,
                },
            )?;
            PageCursor::new(&cursor).map_err(|_| Error::Internal)
        })
        .transpose()?;
    let current = entry.store.ticket_authority(actor, key.clone()).await?;
    if current.value != allowed.value {
        return Err(Error::StaleRevision.into());
    }
    let comments = page
        .items
        .into_iter()
        .map(|comment| {
            Ok(TicketComment {
                id: UpstreamIdDto::try_from(comment.id).map_err(|_| Error::Unavailable)?,
                url: comment.url,
                author: comment.author,
                author_id: comment.author_id,
                body: comment.body,
                original_length: comment.original_length,
                created_at: timestamp(comment.created_at_ms)?,
                updated_at: comment.updated_at_ms.map(timestamp).transpose()?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    // The service signs an issue scope independently of any particular sort or page boundary.
    let comment_scope = core.encode_cursor(
        TICKET_SCOPE,
        &TicketScope {
            settings,
            key: key.to_string(),
            issue: page.issue,
        },
    )?;
    let comment_scope = PageCursor::new(&comment_scope).map_err(|_| Error::Internal)?;
    let key = key.clone();
    let comments = Page::new(comments, next).ok_or(Error::Internal)?;
    let fetched_at = timestamp(page.fetched_at_ms)?;
    let comment_count = super::pages::count(u64::from(page.total))?;
    if let Some(detail) = detail {
        let body = TicketDetail {
            key,
            title: detail.identity.title,
            url: page.url,
            status: detail.status,
            priority: detail.priority,
            assignee: detail.assignee,
            assignee_id: detail.assignee_id,
            reporter: detail.reporter,
            reporter_id: detail.reporter_id,
            issue_type: detail.issue_type,
            labels: detail.labels,
            components: detail.components,
            description: detail.description,
            estimate: detail.estimate,
            updated_at: detail.updated_at_ms.map(timestamp).transpose()?,
            fetched_at,
            warnings: detail.warning.into_iter().collect(),
            comment_scope,
            comment_count,
            comments,
        };
        Ok(Json(success(body, allowed.cursor)?).into_response())
    } else {
        let body = TicketComments {
            key,
            comment_scope,
            comment_count,
            fetched_at,
            comments,
        };
        Ok(Json(success(body, allowed.cursor)?).into_response())
    }
}

fn timestamp(value: i64) -> Result<Timestamp, Error> {
    Timestamp::from_unix_milliseconds(value).ok_or(Error::Unavailable)
}
