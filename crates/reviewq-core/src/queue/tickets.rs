//! One ticket's detail and its comment pages, read from the issue tracker for a ticket the
//! queue holds.

use reviewq_protocol::api::tickets::{
    TicketComment, TicketComments, TicketCommentsResponse, TicketDetail, TicketDetailResponse,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::provider::IssueId;
use reviewq_protocol::ids::{PageCursor, TicketKey};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use serde::{Deserialize, Serialize};

use super::Queue;
use super::tracking::ticket_authority;
use crate::Error;
use crate::actor::Actor;
use crate::providers::issue_trackers::provider;
use crate::providers::paging::Position;

const COMMENTS: &[u8] = b"reviewq-ticket-comments-v1";
const TICKET_SCOPE: &[u8] = b"reviewq-ticket-scope-v1";

/// What a ticket read asks for: the detail with its first comments, or a page of comments in
/// the scope an earlier read handed out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketQuery {
    limit: Option<u16>,
    cursor: Option<String>,
    scope: Option<String>,
    #[serde(default)]
    order: CommentOrder,
    #[serde(default)]
    view: TicketView,
}

/// A ticket read's reply: the detail, or one page of comments.
pub enum TicketReply {
    Detail(Box<TicketDetailResponse>),
    Comments(TicketCommentsResponse),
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

/// A comment page's cursor: the tracker's place after the last comment shown, bound to the
/// settings, ticket, issue, page size and order it was read with.
#[derive(Deserialize, Serialize)]
struct CommentPosition {
    settings: u64,
    limit: u16,
    key: String,
    issue: IssueId,
    order: CommentOrder,
    place: Position,
}

/// The issue a ticket key named when its detail was read, signed apart from any sort or page.
#[derive(Deserialize, Serialize)]
struct TicketScope {
    settings: u64,
    key: String,
    issue: IssueId,
}

impl Queue<'_> {
    /// The ticket `key`'s detail, or a page of its comments, as `query` asks.
    pub async fn ticket(
        &self,
        actor: Actor,
        key: TicketKey,
        query: TicketQuery,
    ) -> Result<TicketReply, Error> {
        let limit = query.limit.unwrap_or(20);
        if !(1..=25).contains(&limit)
            || (query.view == TicketView::Comments) != query.scope.is_some()
            || (query.view == TicketView::Detail && query.cursor.is_some())
        {
            return Err(Error::InvalidRequest);
        }
        let active = self.core.settings().connections().await?;
        let allowed = ticket_authority(self.core, actor.clone(), key.clone()).await?;
        if active.revision != allowed.value.settings {
            return Err(Error::StaleRevision);
        }
        let core = self.core;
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
            return Err(Error::CursorExpired);
        }
        if position.as_ref().is_some_and(|position| {
            position.settings != settings
                || position.key != key.as_str()
                || position.limit != limit
                || position.order != query.order
                || scope
                    .as_ref()
                    .is_some_and(|scope| scope.issue != position.issue)
        }) {
            return Err(Error::CursorExpired);
        }
        let tracker = active.tickets.ok_or(Error::Unavailable)?;
        let order = match query.order {
            CommentOrder::Newest => provider::CommentOrder::Newest,
            CommentOrder::Oldest => provider::CommentOrder::Oldest,
        };
        let (detail, page) = if let Some(scope) = scope {
            let place = position.map(|position| position.place);
            let page = tracker
                .issue_comments(key.clone(), scope.issue, place, limit, order)
                .await?;
            (None, page)
        } else {
            let opened = tracker
                .issue_detail(
                    key.clone(),
                    allowed.value.estimate_fields.clone(),
                    limit,
                    order,
                )
                .await?;
            (Some(opened.detail), opened.comments)
        };
        let next = page
            .next
            .map(|place| {
                let cursor = core.encode_cursor(
                    COMMENTS,
                    &CommentPosition {
                        settings,
                        limit,
                        key: key.to_string(),
                        issue: page.issue.clone(),
                        order: query.order,
                        place,
                    },
                )?;
                PageCursor::new(&cursor).map_err(|_| Error::Internal)
            })
            .transpose()?;
        let current = ticket_authority(core, actor, key.clone()).await?;
        if current.value != allowed.value {
            return Err(Error::StaleRevision);
        }
        let comments = page
            .items
            .into_iter()
            .map(|comment| {
                Ok(TicketComment {
                    id: comment.id,
                    url: comment.url,
                    author: comment.author,
                    author_id: comment.author_id,
                    body: comment.body,
                    original_length: comment.original_length,
                    created_at: Timestamp::from_unix_milliseconds(comment.created_at_ms)
                        .ok_or(Error::Unavailable)?,
                    updated_at: comment
                        .updated_at_ms
                        .map(|time| {
                            Timestamp::from_unix_milliseconds(time).ok_or(Error::Unavailable)
                        })
                        .transpose()?,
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
        let comments = Page::new(comments, next).ok_or(Error::Internal)?;
        let fetched_at =
            Timestamp::from_unix_milliseconds(page.fetched_at_ms).ok_or(Error::Unavailable)?;
        let comment_count = SafeCount::new(u64::from(page.total)).ok_or(Error::Internal)?;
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
                updated_at: detail
                    .updated_at_ms
                    .map(|time| Timestamp::from_unix_milliseconds(time).ok_or(Error::Unavailable))
                    .transpose()?,
                fetched_at,
                warnings: detail.warning.into_iter().collect(),
                comment_scope,
                comment_count,
                comments,
            };
            Ok(TicketReply::Detail(Box::new(Success {
                data: body,
                cursor: allowed.cursor,
            })))
        } else {
            let body = TicketComments {
                key,
                comment_scope,
                comment_count,
                fetched_at,
                comments,
            };
            Ok(TicketReply::Comments(Success {
                data: body,
                cursor: allowed.cursor,
            }))
        }
    }
}
