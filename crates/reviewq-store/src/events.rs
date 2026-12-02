//! The change journal: a bounded window of rows after the head and floor in `store_meta`,
//! each holding the text of the resource keys a write changed. Below it, the keys' text form
//! and same-snapshot projection helpers, which only this crate's features use.

use reviewq_app::access::{AppError, AppFuture};
use reviewq_app::events::{EventLog, MAX_REPLAY_LIMIT, Replay, Snapshot};
use reviewq_protocol::events::{Invalidation, ResetReason, ResourceKey};
use reviewq_protocol::ids::numbers::EventCursor;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{Error, SqliteStore, WriteTransaction};

const RETAINED_EVENTS: i64 = 4096;
const FORMAT: u8 = 1;

/// The floor, the head and the rows after a cursor, read from one snapshot.
pub struct Rows {
    pub floor: u64,
    pub head: u64,
    pub rows: Vec<(u64, String)>,
}

#[derive(Serialize, Deserialize)]
struct StoredInvalidation {
    format: u8,
    keys: Vec<StoredKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discussion: Option<DiscussionObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discussion_denied_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct DiscussionObservation {
    pub(crate) settings: u64,
    pub(crate) observed_at: i64,
    pub(crate) fingerprint: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "id")]
enum StoredKey {
    Queue,
    QueueSync,
    Review(Option<String>),
    Run(Option<String>),
    Session(Option<String>),
    History(Option<String>),
    Changes(Option<String>),
    Discussions(Option<String>),
    Report(Option<String>),
    Action(Option<String>),
    Followup(Option<String>),
    Ticket(Option<String>),
    Notification(Option<String>),
    Settings,
}

impl From<&ResourceKey> for StoredKey {
    fn from(value: &ResourceKey) -> Self {
        match value {
            ResourceKey::Queue => Self::Queue,
            ResourceKey::QueueSync => Self::QueueSync,
            ResourceKey::Review(id) => Self::Review(id.as_ref().map(ToString::to_string)),
            ResourceKey::Run(id) => Self::Run(id.as_ref().map(ToString::to_string)),
            ResourceKey::Session(id) => Self::Session(id.as_ref().map(ToString::to_string)),
            ResourceKey::History(id) => Self::History(id.as_ref().map(ToString::to_string)),
            ResourceKey::Changes(id) => Self::Changes(id.as_ref().map(ToString::to_string)),
            ResourceKey::Discussions(id) => Self::Discussions(id.as_ref().map(ToString::to_string)),
            ResourceKey::Report(id) => Self::Report(id.as_ref().map(ToString::to_string)),
            ResourceKey::Action(id) => Self::Action(id.as_ref().map(ToString::to_string)),
            ResourceKey::Followup(id) => Self::Followup(id.as_ref().map(ToString::to_string)),
            ResourceKey::Ticket(id) => Self::Ticket(id.as_ref().map(ToString::to_string)),
            ResourceKey::Notification(id) => {
                Self::Notification(id.as_ref().map(ToString::to_string))
            }
            ResourceKey::Settings => Self::Settings,
        }
    }
}

impl TryFrom<StoredKey> for ResourceKey {
    type Error = AppError;

    fn try_from(value: StoredKey) -> Result<Self, AppError> {
        fn key<T: std::str::FromStr>(value: Option<String>) -> Result<Option<T>, AppError> {
            value
                .map(|id| id.parse().map_err(|_| AppError::Internal))
                .transpose()
        }
        Ok(match value {
            StoredKey::Queue => Self::Queue,
            StoredKey::QueueSync => Self::QueueSync,
            StoredKey::Review(id) => Self::Review(key(id)?),
            StoredKey::Run(id) => Self::Run(key(id)?),
            StoredKey::Session(id) => Self::Session(key(id)?),
            StoredKey::History(id) => Self::History(key(id)?),
            StoredKey::Changes(id) => Self::Changes(key(id)?),
            StoredKey::Discussions(id) => Self::Discussions(key(id)?),
            StoredKey::Report(id) => Self::Report(key(id)?),
            StoredKey::Action(id) => Self::Action(key(id)?),
            StoredKey::Followup(id) => Self::Followup(key(id)?),
            StoredKey::Ticket(id) => Self::Ticket(key(id)?),
            StoredKey::Notification(id) => Self::Notification(key(id)?),
            StoredKey::Settings => Self::Settings,
        })
    }
}

impl WriteTransaction<'_> {
    /// Records a versioned, bounded journal entry in the mutation transaction.
    pub(crate) fn emit(&mut self, keys: &[ResourceKey]) -> Result<EventCursor, AppError> {
        self.emit_observation(keys, None, None)
    }

    pub(crate) fn emit_observation(
        &mut self,
        keys: &[ResourceKey],
        discussion: Option<DiscussionObservation>,
        discussion_denied_at: Option<u64>,
    ) -> Result<EventCursor, AppError> {
        let invalidation = Invalidation::new(keys.to_vec()).ok_or(AppError::InvalidRequest)?;
        let entry = StoredInvalidation {
            format: FORMAT,
            keys: invalidation.keys().iter().map(StoredKey::from).collect(),
            discussion,
            discussion_denied_at,
        };
        let resources = serde_json::to_string(&entry).map_err(|_| AppError::Internal)?;
        let cursor = record(self, &resources)?;
        self.desktop_changed |= keys
            .iter()
            .any(|key| matches!(key, ResourceKey::Notification(_)));
        EventCursor::try_from(cursor).map_err(|_| AppError::Internal)
    }
}

impl EventLog for SqliteStore {
    fn replay(&self, after: EventCursor, limit: u16) -> AppFuture<'_, Replay> {
        Box::pin(async move {
            if !(1..=MAX_REPLAY_LIMIT).contains(&limit) {
                return Err(AppError::InvalidRequest);
            }
            self.read(move |tx| replay(tx, after, limit)).await
        })
    }
}

/// Appends one row with `resources`, prunes to the retained window, moves the head, and
/// returns the new cursor. The head is announced after commit.
pub fn record(tx: &mut WriteTransaction<'_>, resources: &str) -> Result<u64, Error> {
    let cursor = head(tx)?
        .checked_add(1)
        .and_then(|cursor| i64::try_from(cursor).ok())
        .ok_or(Error::Internal)?;
    let floor = (cursor - RETAINED_EVENTS).max(0);
    tx.execute(
        "INSERT INTO events(cursor, resources) VALUES(?1, ?2)",
        params![cursor, resources],
    )?;
    tx.execute("DELETE FROM events WHERE cursor <= ?1", [floor])?;
    tx.execute(
        "UPDATE store_meta SET event_head = ?1, event_floor = ?2 WHERE singleton = 1",
        params![cursor, floor],
    )?;
    let cursor = cursor.unsigned_abs();
    tx.head = Some(cursor);
    Ok(cursor)
}

/// The head in this transaction's snapshot.
pub fn head(connection: &Connection) -> Result<u64, Error> {
    let value = connection.query_row(
        "SELECT event_head FROM store_meta WHERE singleton = 1",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    u64::try_from(value).map_err(|_| Error::Internal)
}

/// The oldest cursor a replay can still start after.
pub fn floor(connection: &Connection) -> Result<u64, Error> {
    let value = connection.query_row(
        "SELECT event_floor FROM store_meta WHERE singleton = 1",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    u64::try_from(value).map_err(|_| Error::Internal)
}

/// The floor, the head, and up to `limit` rows after `after` in cursor order, from the
/// caller's one snapshot. No rows when `after` is outside the floor and the head.
pub fn rows_after(connection: &Connection, after: u64, limit: u16) -> Result<Rows, Error> {
    let floor = floor(connection)?;
    let head = head(connection)?;
    let mut rows = Vec::new();
    if (floor..=head).contains(&after) {
        let after = i64::try_from(after).map_err(|_| Error::Internal)?;
        let mut statement = connection.prepare_cached(
            "SELECT cursor, resources FROM events WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
        )?;
        let mut found = statement.query(params![after, limit])?;
        while let Some(row) = found.next()? {
            let cursor = u64::try_from(row.get::<_, i64>(0)?).map_err(|_| Error::Internal)?;
            let resources = row
                .get_ref(1)?
                .as_str()
                .map_err(|_| Error::Internal)?
                .to_owned();
            rows.push((cursor, resources));
        }
    }
    Ok(Rows { floor, head, rows })
}

pub(crate) fn snapshot<T>(connection: &Connection, value: T) -> Result<Snapshot<T>, AppError> {
    Ok(Snapshot {
        value,
        cursor: EventCursor::try_from(head(connection)?).map_err(|_| AppError::Internal)?,
    })
}

fn replay(connection: &Connection, after: EventCursor, limit: u16) -> Result<Replay, AppError> {
    let Rows { floor, head, rows } = rows_after(connection, after.get(), limit)?;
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
        let event: StoredInvalidation =
            serde_json::from_str(&resources).map_err(|_| AppError::Internal)?;
        if event.format != FORMAT {
            return Err(AppError::Internal);
        }
        let keys: Vec<_> = event
            .keys
            .into_iter()
            .map(ResourceKey::try_from)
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
