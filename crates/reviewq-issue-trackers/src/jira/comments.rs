//! A ticket's comments, one page at a time, in creation order. The next page starts after the
//! last comment shown: when comments were added or deleted before it, the reader compares
//! creation times to find that place again.

use std::borrow::Cow;
use std::collections::HashSet;

use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{
    CommentOrder, TicketComment, TicketCommentPage,
};
use reviewq_core::providers::paging::Position;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::IssueId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::boards::numeric_id;
use super::client::{Jira, jira_id, number};
use super::issues::optional_label;
use super::list_end::{Next, PageEnd, next_piece};
use super::ticket_link;
use super::tickets::{account_id, time};
use super::wiki::to_markdown;

pub(super) const COMMENTS_PAGE: u16 = 26;

/// Where the next comments start: the place just past the last comment shown, its creation
/// time, and the IDs of the page that showed it, which no later page shows again.
#[derive(Deserialize, Serialize)]
struct CommentPlace {
    offset: u32,
    created: i64,
    shown: Vec<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comments {
    start_at: u32,
    total: u32,
    comments: Vec<Comment>,
}

#[derive(Deserialize)]
struct Comment {
    id: Value,
    author: Option<Value>,
    body: String,
    created: String,
    updated: Option<String>,
}

/// One comment as read, before it is shown.
struct Row {
    id: u64,
    created: i64,
    comment: Comment,
}

impl Jira {
    /// A page of the comments of `key` after `position`, once Jira confirms the ticket is still
    /// the issue `expected_issue` the reader opened. Jira checks access on both reads and
    /// applies comment visibility on the second.
    pub(super) async fn authorized_comments(
        &self,
        key: TicketKey,
        expected_issue: IssueId,
        position: Option<Position>,
        limit: u16,
        order: CommentOrder,
    ) -> Result<TicketCommentPage, Error> {
        let result = async {
            let (issue, _) = self.ticket_fields(&key, "project".into()).await?;
            if number(expected_issue.as_str()) != Ok(issue) {
                return Err(Error::CursorExpired);
            }
            let place = position
                .as_ref()
                .map(Position::read::<CommentPlace>)
                .transpose()?;
            self.ticket_comments(&key, issue, place, limit, order).await
        }
        .await;
        self.invalidate_on_denial(&key, result)
    }

    /// The first comments of `issue`, read with its detail.
    pub(super) async fn first_comments(
        &self,
        key: &TicketKey,
        issue: u64,
        limit: u16,
        order: CommentOrder,
    ) -> Result<TicketCommentPage, Error> {
        self.ticket_comments(key, issue, None, limit, order).await
    }

    async fn ticket_comments(
        &self,
        key: &TicketKey,
        issue: u64,
        place: Option<CommentPlace>,
        limit: u16,
        order: CommentOrder,
    ) -> Result<TicketCommentPage, Error> {
        if !(1..=COMMENTS_PAGE).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let (start, total, rows) = match &place {
            None => self.comment_rows(issue, order, 0, limit).await?,
            Some(place) => self.after_place(issue, order, place, limit).await?,
        };
        let url = ticket_link(&self.site, key);
        let read = u32::try_from(rows.len()).map_err(|_| Error::Unavailable)?;
        let end = start.saturating_add(read);
        let shown = place.as_ref().map_or(&[][..], |place| &place.shown[..]);
        let mut seen = HashSet::with_capacity(rows.len());
        let rows = rows
            .into_iter()
            .filter(|row| place.as_ref().is_none_or(|place| after(order, place, row)))
            .filter(|row| !shown.contains(&row.id) && seen.insert(row.id))
            .collect::<Vec<_>>();
        let goes_on = matches!(
            next_piece(PageEnd::Counted {
                start,
                received: read,
                total,
            })?,
            Next::Offset
        );
        // A page whose comments were all shown before goes on from the same place.
        let next = match (rows.last(), &place) {
            (Some(last), _) if goes_on => Some(Position::new(&CommentPlace {
                offset: end,
                created: last.created,
                shown: rows.iter().map(|row| row.id).collect(),
            })?),
            (None, Some(place)) if goes_on => Some(Position::new(&CommentPlace {
                offset: end,
                created: place.created,
                shown: place.shown.clone(),
            })?),
            _ => None,
        };
        let items = rows
            .into_iter()
            .map(|row| shown_comment(url.as_str(), row))
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(TicketCommentPage {
            issue: jira_id(issue)?,
            url: url.into(),
            fetched_at_ms: jiff::Timestamp::now().as_millisecond(),
            items,
            total,
            next,
        })
    }

    /// The page that starts at the first comment after `place`. It reads from one comment
    /// before the place first, which is all it takes while nothing before it changed. When the
    /// place moved, it gallops one comment at a time, doubling the step, to a comment on each
    /// side, then halves to the first comment after the place.
    async fn after_place(
        &self,
        issue: u64,
        order: CommentOrder,
        place: &CommentPlace,
        limit: u16,
    ) -> Result<(u32, u32, Vec<Row>), Error> {
        let guess = place.offset.saturating_sub(1);
        let (start, total, rows) = self
            .comment_rows(issue, order, guess, limit.saturating_add(1))
            .await?;
        let first_after = rows.iter().position(|row| after(order, place, row));
        let (mut before, mut later) = match first_after {
            Some(0) if start > 0 => (None, start),
            Some(index) => {
                let mut rows = rows;
                rows.drain(..index);
                rows.truncate(usize::from(limit));
                let index = u32::try_from(index).map_err(|_| Error::Unavailable)?;
                return Ok((start + index, total, rows));
            }
            None if rows.len() > usize::from(limit) => {
                let last = u32::try_from(rows.len() - 1).map_err(|_| Error::Unavailable)?;
                (Some(start + last), u32::MAX)
            }
            None if rows.is_empty() && total > 0 && start >= total => (None, total),
            None => return Ok((start, total, Vec::new())),
        };
        if before.is_none() {
            // Gallop back from the first comment known to come after the place.
            let mut step = 1;
            while later > 0 {
                let at = later.saturating_sub(step);
                if self.probe(issue, order, place, at).await? != Some(false) {
                    later = at;
                    step = step.saturating_mul(2);
                } else {
                    before = Some(at);
                    break;
                }
            }
        } else if later == u32::MAX {
            // Gallop forward from the last comment known to come before the place.
            let mut step = 1;
            let mut known = before.unwrap_or_default();
            loop {
                let at = known.saturating_add(step);
                if self.probe(issue, order, place, at).await? == Some(false) {
                    known = at;
                    before = Some(at);
                    step = step.saturating_mul(2);
                } else {
                    later = at;
                    break;
                }
            }
        }
        while before.map_or(0, |before| before + 1) < later {
            let low = before.map_or(0, |before| before + 1);
            let middle = low + (later - low) / 2;
            if self.probe(issue, order, place, middle).await? == Some(false) {
                before = Some(middle);
            } else {
                later = middle;
            }
        }
        self.comment_rows(issue, order, later, limit).await
    }

    /// Whether the comment at `at` comes after `place`; `None` past the last comment.
    async fn probe(
        &self,
        issue: u64,
        order: CommentOrder,
        place: &CommentPlace,
        at: u32,
    ) -> Result<Option<bool>, Error> {
        let (_, _, rows) = self.comment_rows(issue, order, at, 1).await?;
        Ok(rows.first().map(|row| after(order, place, row)))
    }

    /// Up to `limit` comments of `issue` from `start`, with Jira's total. A repeated comment is
    /// dropped.
    async fn comment_rows(
        &self,
        issue: u64,
        order: CommentOrder,
        start: u32,
        limit: u16,
    ) -> Result<(u32, u32, Vec<Row>), Error> {
        let ordering = match order {
            CommentOrder::Newest => "-created",
            CommentOrder::Oldest => "created",
        };
        let page: Comments = self
            .read_page(
                &format!("rest/api/2/issue/{issue}/comment"),
                &[
                    ("orderBy", ordering.into()),
                    ("startAt", start.to_string()),
                    ("maxResults", limit.to_string()),
                ],
            )
            .await?;
        if page.start_at != start {
            return Err(Error::Unavailable);
        }
        let mut ids = HashSet::with_capacity(page.comments.len());
        let mut rows = Vec::with_capacity(page.comments.len());
        for comment in page.comments {
            let id = numeric_id(&comment.id).ok_or(Error::Unavailable)?;
            if ids.insert(id) {
                rows.push(Row {
                    id,
                    created: time(&comment.created)?,
                    comment,
                });
            }
        }
        Ok((start, page.total, rows))
    }
}

/// Whether `row` comes after `place` in `order`. A comment with the place's time that its page
/// did not show comes after it.
fn after(order: CommentOrder, place: &CommentPlace, row: &Row) -> bool {
    if place.shown.contains(&row.id) {
        return false;
    }
    match order {
        CommentOrder::Newest => row.created <= place.created,
        CommentOrder::Oldest => row.created >= place.created,
    }
}

fn shown_comment(url: &str, row: Row) -> Result<TicketComment, Error> {
    let Row {
        id,
        created,
        comment,
    } = row;
    let original_length =
        u32::try_from(comment.body.encode_utf16().count()).map_err(|_| Error::Unavailable)?;
    let body = match to_markdown(&comment.body) {
        Cow::Borrowed(_) => comment.body,
        Cow::Owned(converted) => converted,
    };
    Ok(TicketComment {
        id: jira_id(id)?,
        url: format!("{url}?focusedCommentId={id}#comment-{id}"),
        author_id: comment
            .author
            .as_ref()
            .map(account_id)
            .transpose()?
            .flatten(),
        author: comment
            .author
            .as_ref()
            .and_then(|author| optional_label(author, "displayName")),
        body,
        original_length,
        created_at_ms: created,
        updated_at_ms: comment.updated.as_deref().map(time).transpose()?,
    })
}
