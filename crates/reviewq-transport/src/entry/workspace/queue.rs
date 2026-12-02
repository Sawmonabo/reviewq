use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::{OriginalUri, State};
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::queue::{
    MAX_QUEUE_PAGE, QueueFilter, QueueOrder, QueueOwnership, QueuePhase, SprintFilter, SprintPair,
};
use reviewq_core::settings::workspace::{MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES};
use reviewq_protocol::api::queue as dto;

use crate::entry::{ApiError, Entry};

pub(in crate::entry) async fn list(
    State(entry): State<Arc<Entry>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Json<dto::QueuePageResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let (query, limit, cursor) = parse_query(uri.query().unwrap_or_default())?;
    Ok(Json(
        entry
            .core
            .queue()
            .list(&entry.source, actor, query, limit, cursor.as_deref())
            .await?,
    ))
}

fn parse_query(raw: &str) -> Result<(QueueFilter, u16, Option<String>), Error> {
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
            "boardId" if filter.boards.len() < MAX_CONFIGURED_BOARDS => {
                filter.boards.push(number(value)?)
            }
            "projectId" if filter.projects.len() < MAX_CONFIGURED_REPOSITORIES => {
                filter.projects.push(number(value)?)
            }
            "sprintPair" if filter.pairs.len() < 32 => filter.pairs.push(pair(value)?),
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
            "authorId" => filter.author = Some(number(value)?),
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

pub(super) fn pair(value: &str) -> Result<SprintPair, Error> {
    let (board, sprint) = value.split_once(':').ok_or(Error::InvalidRequest)?;
    Ok(SprintPair {
        board: number(board)?,
        sprint: number(sprint)?,
    })
}

fn number(value: &str) -> Result<u64, Error> {
    let number = value.parse::<u64>().map_err(|_| Error::InvalidRequest)?;
    if !(1..=i64::MAX as u64).contains(&number) || value != number.to_string() {
        return Err(Error::InvalidRequest);
    }
    Ok(number)
}
