use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{Stream, stream};
use reviewq_app::access::AppError;
use reviewq_app::events::Replay;
use reviewq_protocol::events::{Invalidation, ResetEvent, ResetReason};
use reviewq_protocol::ids::numbers::EventCursor;
use serde::Deserialize;
use tokio::sync::{OwnedSemaphorePermit, watch};

use super::error::ApiQuery as Query;
use super::{ApiError, Entry};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscribe {
    after: Option<String>,
}

pub(super) async fn feed(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Query(query): Query<Subscribe>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    entry.auth.browser_actor(&headers, false)?;
    if headers.get_all("last-event-id").iter().count() > 1 {
        return Err(AppError::InvalidRequest.into());
    }
    let after = match headers.get("last-event-id") {
        Some(value) => Some(value.to_str().map_err(|_| AppError::InvalidRequest)?),
        None => query.after.as_deref(),
    };
    let updates = entry.commits.clone();
    let after = match after {
        Some(value) => value.parse().map_err(|_| AppError::InvalidRequest)?,
        None => *updates.borrow(),
    };
    let permit = entry
        .event_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::Busy)?;
    let feed = Feed {
        shutdown: entry.shutdown.clone(),
        entry,
        updates,
        after,
        pending: VecDeque::new(),
        finished: false,
        _permit: permit,
    };
    Ok(Sse::new(stream::unfold(feed, Feed::next))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

struct Feed {
    entry: Arc<Entry>,
    updates: watch::Receiver<EventCursor>,
    shutdown: watch::Receiver<bool>,
    after: EventCursor,
    pending: VecDeque<(EventCursor, Invalidation)>,
    finished: bool,
    _permit: OwnedSemaphorePermit,
}

impl Feed {
    async fn next(mut self) -> Option<(Result<Event, Infallible>, Self)> {
        loop {
            if self.finished || *self.shutdown.borrow() {
                return None;
            }
            if let Some((cursor, change)) = self.pending.pop_front() {
                self.after = cursor;
                let event = Event::default()
                    .id(cursor.to_string())
                    .event("invalidate")
                    .json_data(change)
                    .ok()?;
                return Some((Ok(event), self));
            }
            self.updates.borrow_and_update();
            match self.entry.store.replay(self.after, 64).await {
                Ok(Replay::Batch { events, .. }) if !events.is_empty() => {
                    self.pending.extend(events);
                }
                Ok(Replay::Batch { .. }) => {
                    tokio::select! {
                        updated = self.updates.changed() => if updated.is_err() { return None; },
                        _ = self.shutdown.changed() => return None,
                    }
                }
                replay => {
                    let reason = match replay {
                        Ok(Replay::Reset { reason, .. }) => reason,
                        _ => ResetReason::StreamLag,
                    };
                    self.finished = true;
                    let reset = Event::default()
                        .event("reset")
                        .json_data(ResetEvent { reason })
                        .ok()?;
                    return Some((Ok(reset), self));
                }
            }
        }
    }
}
