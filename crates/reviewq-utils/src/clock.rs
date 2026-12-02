//! Wall-clock time since the Unix epoch. Each caller chooses its own answer for a clock set
//! before 1970.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch, or `None` for a clock before it or past `i64`.
pub fn unix_millis() -> Option<i64> {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(elapsed.as_millis()).ok()
}

/// Whole seconds since the Unix epoch, or `None` for a clock before it.
pub fn unix_seconds() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}
