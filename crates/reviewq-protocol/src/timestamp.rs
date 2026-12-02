//! The one time value on the wire.

use serde::Serialize;

/// An RFC 3339 UTC timestamp with exact millisecond precision and a trailing Z.
// Its text has one width, so it orders as text in time order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Timestamp(#[schemars(schema_with = "timestamp_schema")] Box<str>);

impl Timestamp {
    pub fn from_unix_milliseconds(value: i64) -> Option<Self> {
        let timestamp = jiff::Timestamp::from_millisecond(value).ok()?;
        Self::new(&format!("{timestamp:.3}"))
    }

    /// Accepts a valid calendar date written as YYYY-MM-DDTHH:MM:SS.sssZ.
    pub fn new(value: &str) -> Option<Self> {
        if value.len() != 24 {
            return None;
        }
        let date: jiff::civil::DateTime = value.strip_suffix('Z')?.parse().ok()?;
        (format!("{date:.3}Z") == value).then(|| Self(value.into()))
    }
}

fn timestamp_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "format": "date-time",
        "pattern": r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z$",
    })
}
