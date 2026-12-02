use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::{OriginalUri, State};
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::queue::{ArchiveFilter, MAX_QUEUE_PAGE};
use reviewq_protocol::api::queue as dto;

use super::queue;
use crate::entry::{ApiError, Entry};

pub(in crate::entry) async fn list(
    State(entry): State<Arc<Entry>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Json<dto::archive::ArchivePageResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let (query, limit, cursor) = parse_query(uri.query().unwrap_or_default())?;
    Ok(Json(
        entry
            .core
            .queue()
            .archive(&entry.source, actor, query, limit, cursor.as_deref())
            .await?,
    ))
}

fn parse_query(raw: &str) -> Result<(ArchiveFilter, u16, Option<String>), Error> {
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
            "sprintPair" if query.pairs.len() < 32 => query.pairs.push(queue::pair(&value)?),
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
