//! Atomic resource snapshots and the committed invalidation journal: the text each write
//! records for the keys it changed, and the replay that reads it back for the live updates.

use reviewq_protocol::events::{Invalidation, ResetReason, ResourceKey, ResourceKind};
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_store::WriteTransaction;
use reviewq_store::events::{self as journal, Rows};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::Core;
use crate::access::{AppError, AppFuture};
use crate::notifications::DESKTOP;

/// Maximum count of committed journal rows in one replay call.
pub const MAX_REPLAY_LIMIT: u16 = 128;
/// A projection and the event head observed in the same read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot<T> {
    pub value: T,
    pub cursor: EventCursor,
}

/// A bounded, ordered committed journal range or the need to restart the read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Replay {
    Batch {
        floor: EventCursor,
        head: EventCursor,
        /// Rows strictly after the requested cursor, in ascending cursor order.
        events: Vec<(EventCursor, Invalidation)>,
    },
    Reset {
        floor: EventCursor,
        head: EventCursor,
        reason: ResetReason,
    },
}

/// Reads durable replay independently of any live notification channel.
pub trait EventLog: Send + Sync {
    /// Reads up to `limit` committed rows after the given head in one snapshot.
    ///
    /// Rejects zero or a limit above `MAX_REPLAY_LIMIT`. Below-floor or
    /// above-head cursors return a reset with the same snapshot's bounds.
    fn replay(&self, after: EventCursor, limit: u16) -> AppFuture<'_, Replay>;
}

impl EventLog for Core {
    fn replay(&self, after: EventCursor, limit: u16) -> AppFuture<'_, Replay> {
        Box::pin(replay(self, after, limit))
    }
}

/// The text of one journal row: the keys in their protocol form, `{kind, id}`, and the
/// discussion fields that queue's discussion check reads back from the journal.
#[derive(Serialize)]
struct Entry<'a> {
    keys: &'a [ResourceKey],
    #[serde(skip_serializing_if = "Option::is_none")]
    discussion: Option<DiscussionObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    discussion_denied_at: Option<u64>,
}

/// The keys of a recorded row, as replay reads them back.
#[derive(Deserialize)]
struct Recorded {
    keys: Vec<RecordedKey>,
}

#[derive(Deserialize)]
struct RecordedKey {
    kind: ResourceKind,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct DiscussionObservation {
    pub(crate) settings: u64,
    pub(crate) observed_at: i64,
    pub(crate) fingerprint: [u8; 32],
}

/// For the live-update stream: a batch of key lists, or a reset with its reason.
pub async fn replay(core: &Core, after: EventCursor, limit: u16) -> Result<Replay, AppError> {
    if !(1..=MAX_REPLAY_LIMIT).contains(&limit) {
        return Err(AppError::InvalidRequest);
    }
    core.store()
        .read(move |tx| read_replay(tx, after, limit))
        .await
}

/// Records a bounded journal row for `keys` in the write and returns its cursor.
pub(crate) fn record(
    tx: &mut WriteTransaction<'_>,
    keys: &[ResourceKey],
) -> Result<EventCursor, AppError> {
    record_observation(tx, keys, None, None)
}

/// `record` with the discussion fields queue's discussion check keeps in the journal row.
/// A row with a notification key also wakes the desktop dispatcher.
pub(crate) fn record_observation(
    tx: &mut WriteTransaction<'_>,
    keys: &[ResourceKey],
    discussion: Option<DiscussionObservation>,
    discussion_denied_at: Option<u64>,
) -> Result<EventCursor, AppError> {
    let invalidation = Invalidation::new(keys.to_vec()).ok_or(AppError::InvalidRequest)?;
    let entry = Entry {
        keys: invalidation.keys(),
        discussion,
        discussion_denied_at,
    };
    let resources = serde_json::to_string(&entry).map_err(|_| AppError::Internal)?;
    let cursor = journal::record(tx, &resources)?;
    if keys
        .iter()
        .any(|key| matches!(key, ResourceKey::Notification(_)))
    {
        tx.touch(DESKTOP);
    }
    EventCursor::try_from(cursor).map_err(|_| AppError::Internal)
}

/// The value with the journal head of the same snapshot.
pub(crate) fn snapshot<T>(connection: &Connection, value: T) -> Result<Snapshot<T>, AppError> {
    Ok(Snapshot {
        value,
        cursor: EventCursor::try_from(journal::head(connection)?)
            .map_err(|_| AppError::Internal)?,
    })
}

fn read_replay(
    connection: &Connection,
    after: EventCursor,
    limit: u16,
) -> Result<Replay, AppError> {
    let Rows { floor, head, rows } = journal::rows_after(connection, after.get(), limit)?;
    let floor = EventCursor::try_from(floor).map_err(|_| AppError::Internal)?;
    let head = EventCursor::try_from(head).map_err(|_| AppError::Internal)?;
    let reason = if after < floor {
        Some(ResetReason::CursorExpired)
    } else if after > head {
        Some(ResetReason::CursorAhead)
    } else {
        None
    };
    if let Some(reason) = reason {
        return Ok(Replay::Reset {
            floor,
            head,
            reason,
        });
    }

    let mut events = Vec::with_capacity(rows.len());
    for (cursor, resources) in rows {
        let cursor = EventCursor::try_from(cursor).map_err(|_| AppError::Internal)?;
        let recorded: Recorded =
            serde_json::from_str(&resources).map_err(|_| AppError::Internal)?;
        let keys: Vec<_> = recorded
            .keys
            .into_iter()
            .map(resource_key)
            .collect::<Result<_, _>>()?;
        let invalidation = Invalidation::new(keys).ok_or(AppError::Internal)?;
        events.push((cursor, invalidation));
    }
    Ok(Replay::Batch {
        floor,
        head,
        events,
    })
}

/// A recorded key as protocol's `ResourceKey`. A family key carries no ID, and a stored ID
/// that does not parse is internal.
fn resource_key(key: RecordedKey) -> Result<ResourceKey, AppError> {
    fn id<T: std::str::FromStr>(id: Option<String>) -> Result<Option<T>, AppError> {
        id.map(|id| id.parse().map_err(|_| AppError::Internal))
            .transpose()
    }
    let RecordedKey { kind, id: value } = key;
    Ok(match kind {
        ResourceKind::Queue | ResourceKind::QueueSync | ResourceKind::Settings
            if value.is_some() =>
        {
            return Err(AppError::Internal);
        }
        ResourceKind::Queue => ResourceKey::Queue,
        ResourceKind::QueueSync => ResourceKey::QueueSync,
        ResourceKind::Settings => ResourceKey::Settings,
        ResourceKind::Review => ResourceKey::Review(id(value)?),
        ResourceKind::Run => ResourceKey::Run(id(value)?),
        ResourceKind::Session => ResourceKey::Session(id(value)?),
        ResourceKind::History => ResourceKey::History(id(value)?),
        ResourceKind::Changes => ResourceKey::Changes(id(value)?),
        ResourceKind::Discussions => ResourceKey::Discussions(id(value)?),
        ResourceKind::Report => ResourceKey::Report(id(value)?),
        ResourceKind::Action => ResourceKey::Action(id(value)?),
        ResourceKind::Followup => ResourceKey::Followup(id(value)?),
        ResourceKind::Ticket => ResourceKey::Ticket(id(value)?),
        ResourceKind::Notification => ResourceKey::Notification(id(value)?),
    })
}
