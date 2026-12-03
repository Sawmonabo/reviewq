//! What every route answers with: its data in `Success` with the event cursor, and the path and
//! count values it reads and writes.

use reviewq_core::Error;
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::reply::Success;

pub(crate) fn success<T>(data: T, cursor: EventCursor) -> Result<Success<T>, Error> {
    Ok(Success { data, cursor })
}

pub(crate) fn parse<T: std::str::FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}

pub(crate) fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}
