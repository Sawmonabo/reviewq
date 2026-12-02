//! Atomic resource snapshots and the committed invalidation journal.

use reviewq_protocol::events::{Invalidation, ResetReason};
use reviewq_protocol::ids::numbers::EventCursor;

use crate::access::AppFuture;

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
