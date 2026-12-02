//! The change journal: a bounded window of rows after the head and floor in `store_meta`, each
//! holding the text a feature wrote for what a write changed, which the store does not read.
//! And topics: the names features give to changes a background job waits for.

use std::sync::{Mutex, PoisonError};

use rusqlite::{Connection, params};
use tokio::sync::watch;

use crate::{Error, WriteTransaction};

const RETAINED_EVENTS: i64 = 4096;

/// A name a feature gives to one kind of change that a background job waits for. The text is
/// for people reading logs; only equality matters.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Topic(&'static str);

impl Topic {
    pub const fn new(name: &'static str) -> Self {
        Self(name)
    }
}

/// Wakes when a commit touched any of its topics since the job last looked. Ten commits before
/// the job looks give one wake.
pub struct Subscription {
    receiver: watch::Receiver<()>,
}

impl Subscription {
    /// Waits for a commit that touched one of the topics. `Err` once the store has gone.
    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.receiver.changed().await
    }

    /// Marks every wake so far as seen, so a wake raised by the job's own writes during the
    /// pass it is about to make is dropped.
    pub fn mark_seen(&mut self) {
        self.receiver.borrow_and_update();
    }
}

/// The floor, the head and the rows after a cursor, read from one snapshot.
pub struct Rows {
    pub floor: u64,
    pub head: u64,
    pub rows: Vec<(u64, String)>,
}

/// Every live subscription. A subscription that has gone is dropped from the list; dropping the
/// list with the store ends every subscription.
#[derive(Default)]
pub(crate) struct Subscribers(Mutex<Vec<Subscriber>>);

impl Subscribers {
    pub(crate) fn subscribe(&self, topics: &[Topic]) -> Subscription {
        let (sender, receiver) = watch::channel(());
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|subscriber| !subscriber.sender.is_closed());
        list.push(Subscriber {
            topics: topics.into(),
            sender,
        });
        Subscription { receiver }
    }

    /// Wakes every subscription whose topics hold one of `touched`.
    pub(crate) fn announce(&self, touched: &[Topic]) {
        if touched.is_empty() {
            return;
        }
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|subscriber| !subscriber.sender.is_closed());
        for subscriber in list.iter() {
            if subscriber
                .topics
                .iter()
                .any(|topic| touched.contains(topic))
            {
                subscriber.sender.send_replace(());
            }
        }
    }
}

/// One subscription's topics and the sender that wakes it.
struct Subscriber {
    topics: Box<[Topic]>,
    sender: watch::Sender<()>,
}

/// Appends one row with `resources`, prunes to the retained window, moves the head, and
/// returns the new cursor. The head is announced after commit. The floor never moves down, so
/// a journal emptied with its floor at the head keeps refusing cursors below it.
pub fn record(tx: &mut WriteTransaction<'_>, resources: &str) -> Result<u64, Error> {
    let cursor = head(tx)?
        .checked_add(1)
        .and_then(|cursor| i64::try_from(cursor).ok())
        .ok_or(Error::Internal)?;
    let floor = i64::try_from(floor(tx)?)
        .map_err(|_| Error::Internal)?
        .max(cursor - RETAINED_EVENTS);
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
