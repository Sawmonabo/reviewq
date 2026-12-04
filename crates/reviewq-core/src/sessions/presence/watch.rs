//! The watch that decides whether silence counts: since when ReviewQ has watched presences
//! without a break, and the one rule of presence that reads it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;

/// How long a presence may stay silent before it counts as gone.
pub(crate) const SILENCE: Duration = Duration::from_secs(30);
/// How long ReviewQ watches without a break before silence counts: the 30 seconds a presence
/// may stay silent, and one more of its 5-second reports.
const WATCH_BEFORE_SILENCE_COUNTS: Duration = Duration::from_secs(35);
/// How far the wall clock may move apart from elapsed time between two reads. More means the
/// machine slept or the clock was set, and stored report times say nothing yet.
const CLOCK_TOLERANCE: Duration = Duration::from_secs(5);
/// How often ReviewQ reads the watch at least, from its periodic tick. Readings further apart
/// than this and the tolerance mean ReviewQ was not running.
pub const WATCH_TICK: Duration = Duration::from_secs(10);

/// Since when ReviewQ has watched presences without a break. One per open store.
pub(crate) struct PresenceWatch(Mutex<Watch>);

impl PresenceWatch {
    /// A watch that begins now, as ReviewQ opens its store.
    pub(crate) fn start() -> Self {
        let now = Instant::now();
        Self(Mutex::new(Watch {
            since: now,
            read: (now, SystemTime::now()),
        }))
    }

    /// The wall-clock time in Unix milliseconds, and whether the watch has run long enough
    /// for silence to count. Starts the watch again when the wall clock and elapsed time moved
    /// apart since the last read, or when that read is longer ago than a tick allows.
    pub(crate) fn now(&self) -> (i64, bool) {
        let now = (Instant::now(), SystemTime::now());
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let elapsed = now.0.duration_since(watch.read.0);
        let apart = match now.1.duration_since(watch.read.1) {
            Ok(wall) => wall.abs_diff(elapsed),
            Err(backwards) => backwards.duration() + elapsed,
        };
        if apart > CLOCK_TOLERANCE || elapsed > WATCH_TICK + CLOCK_TOLERANCE {
            watch.since = now.0;
        }
        watch.read = now;
        let established = now.0.duration_since(watch.since) >= WATCH_BEFORE_SILENCE_COUNTS;
        let wall = now.1.duration_since(UNIX_EPOCH).unwrap_or_default();
        (millis(wall), established)
    }

    /// As if ReviewQ had watched without a break for as long as silence needs to count.
    #[cfg(test)]
    pub(crate) fn watched_long_enough(&self) {
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        watch.since = now
            .checked_sub(WATCH_BEFORE_SILENCE_COUNTS)
            .unwrap_or(watch.since);
        watch.read = (now, SystemTime::now());
    }

    /// As if ReviewQ had been stopped for `gap` since the last reading, which moves both clocks.
    #[cfg(test)]
    pub(crate) fn stopped_for(&self, gap: Duration) {
        let mut watch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (elapsed, wall) = watch.read;
        watch.read = (elapsed.checked_sub(gap).unwrap_or(elapsed), wall - gap);
    }

    /// The state of a presence that last reported at `seen`, now.
    fn state(&self, seen: i64) -> PresenceState {
        let (wall, established) = self.now();
        presence_state(seen, established, wall)
    }
}

struct Watch {
    since: Instant,
    read: (Instant, SystemTime),
}

/// Whether a session's agent is there, as its last report and the watch tell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PresenceState {
    Live,
    Unknown,
    Gone,
}

/// The one rule of presence: a report at `seen_at_ms` (0 once ended) at wall-clock time
/// `now_ms`, with the watch `established` or not.
pub(crate) fn presence_state(seen_at_ms: i64, established: bool, now_ms: i64) -> PresenceState {
    if seen_at_ms == 0 {
        PresenceState::Gone
    } else if live(seen_at_ms, now_ms) {
        PresenceState::Live
    } else if established {
        PresenceState::Gone
    } else {
        PresenceState::Unknown
    }
}

/// Registers `reviewq_presence_live(seen_at_ms)` and `reviewq_presence_gone(seen_at_ms)` on
/// a connection of the store that owns `watch`.
pub(crate) fn register(db: &Connection, watch: &Arc<PresenceWatch>) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS;
    let live = Arc::clone(watch);
    db.create_scalar_function("reviewq_presence_live", 1, flags, move |context| {
        Ok(context
            .get::<Option<i64>>(0)?
            .map(|seen| live.state(seen) == PresenceState::Live))
    })?;
    let gone = Arc::clone(watch);
    db.create_scalar_function("reviewq_presence_gone", 1, flags, move |context| {
        Ok(context
            .get::<Option<i64>>(0)?
            .map(|seen| gone.state(seen) == PresenceState::Gone))
    })
}

/// Whether a report at `seen` is live at wall-clock time `wall`.
fn live(seen: i64, wall: i64) -> bool {
    seen > wall.saturating_sub(millis(SILENCE))
        && seen <= wall.saturating_add(millis(CLOCK_TOLERANCE))
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
