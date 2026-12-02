//! Every number ID once: a decimal string on the wire, a non-negative integer that fits
//! SQLite's signed integer in Rust; and the two counts that are JSON integers.

use serde::{Deserialize, Deserializer, Serialize, de};

use super::InvalidId;

/// Makes a number ID: at least `$minimum` and at most `MAX_SQLITE_INTEGER`, written on the wire
/// as a canonical decimal string.
#[doc(hidden)]
#[macro_export]
macro_rules! number_id {
    ($(#[$doc:meta])* $name:ident, $minimum:literal, $schema:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, schemars::JsonSchema)]
        pub struct $name(#[schemars(schema_with = $schema)] u64);

        impl $name {
            pub const fn get(self) -> u64 {
                self.0
            }

            pub fn as_sqlite_integer(self) -> i64 {
                self.0 as i64
            }
        }

        impl TryFrom<u64> for $name {
            type Error = $crate::ids::InvalidId;

            fn try_from(value: u64) -> Result<Self, Self::Error> {
                if !($minimum..=$crate::ids::numbers::MAX_SQLITE_INTEGER).contains(&value) {
                    return Err($crate::ids::InvalidId);
                }
                Ok(Self(value))
            }
        }

        impl TryFrom<i64> for $name {
            type Error = $crate::ids::InvalidId;

            fn try_from(value: i64) -> Result<Self, Self::Error> {
                Self::try_from(u64::try_from(value).map_err(|_| $crate::ids::InvalidId)?)
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = $crate::ids::InvalidId;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                $crate::ids::numbers::read_decimal(value)
                    .ok_or($crate::ids::InvalidId)
                    .and_then(Self::try_from)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, output: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                ::std::fmt::Display::fmt(&self.0, output)
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&self.0)
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                let value = <Box<str> as ::serde::Deserialize>::deserialize(deserializer)?;
                value
                    .parse()
                    .map_err(|_| ::serde::de::Error::custom(concat!("invalid ", stringify!($name))))
            }
        }
    };
}

/// The largest integer SQLite stores, and so the largest number ID.
pub const MAX_SQLITE_INTEGER: u64 = i64::MAX as u64;
/// The largest integer a JSON reader holds exactly.
pub const MAX_JSON_INTEGER: u64 = 9_007_199_254_740_991;

number_id!(
    /// A logical settings or decision revision.
    Revision,
    0,
    "counter_schema"
);
number_id!(
    /// A durable event cursor serialized as a canonical decimal string.
    EventCursor,
    0,
    "counter_schema"
);
number_id!(
    /// The monotonically advanced claim fence of one durable delivery.
    DeliveryFence,
    0,
    "counter_schema"
);

impl Revision {
    pub const ZERO: Self = Self(0);

    pub fn checked_add(self, increment: u64) -> Option<Self> {
        Self::try_from(self.0.checked_add(increment)?).ok()
    }
}

impl EventCursor {
    pub const ZERO: Self = Self(0);

    pub fn checked_add(self, increment: u64) -> Option<Self> {
        Self::try_from(self.0.checked_add(increment)?).ok()
    }
}

impl DeliveryFence {
    pub fn checked_add(self, increment: u64) -> Option<Self> {
        Self::try_from(self.0.checked_add(increment)?).ok()
    }
}

/// A nonnegative, exactly representable JSON count or byte offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct SafeCount(#[schemars(schema_with = "count_schema")] u64);

impl SafeCount {
    pub fn new(value: u64) -> Option<Self> {
        (value <= MAX_JSON_INTEGER).then_some(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for SafeCount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u64::deserialize(deserializer)?)
            .ok_or_else(|| de::Error::custom("expected a nonnegative safe integer"))
    }
}

/// The revision of one finding or note. It starts at 1 and advances with each accepted
/// change; a write equal to the stored record leaves it unchanged.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RecordRevision(u64);

impl RecordRevision {
    /// The revision of a newly saved record.
    pub const FIRST: Self = Self(1);

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn as_sqlite_integer(self) -> i64 {
        self.0 as i64
    }

    /// The revision after this one, or `None` past SQLite's integer range.
    pub fn next(self) -> Option<Self> {
        Self::try_from(self.0.checked_add(1)?).ok()
    }
}

impl TryFrom<u64> for RecordRevision {
    type Error = InvalidId;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if !(1..=MAX_SQLITE_INTEGER).contains(&value) {
            return Err(InvalidId);
        }
        Ok(Self(value))
    }
}

impl TryFrom<i64> for RecordRevision {
    type Error = InvalidId;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::try_from(u64::try_from(value).map_err(|_| InvalidId)?)
    }
}

impl std::str::FromStr for RecordRevision {
    type Err = InvalidId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        read_decimal(value)
            .ok_or(InvalidId)
            .and_then(Self::try_from)
    }
}

impl std::fmt::Display for RecordRevision {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, output)
    }
}

/// A canonical decimal: one to 19 digits with no leading zero, which `u64` holds.
pub(crate) fn read_decimal(value: &str) -> Option<u64> {
    if value.is_empty()
        || value.len() > 19
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

pub(crate) fn counter_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    decimal_schema(true)
}

pub(crate) fn positive_decimal_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    decimal_schema(false)
}

fn decimal_schema(include_zero: bool) -> schemars::Schema {
    // Shorter positive decimals fit. For equal length, each choice first
    // differs from the signed SQLite limit at one digit.
    let limit = MAX_SQLITE_INTEGER.to_string();
    let mut choices = Vec::new();
    if include_zero {
        choices.push("0".to_owned());
    }
    choices.push(format!("[1-9][0-9]{{0,{}}}", limit.len() - 2));
    for (index, digit) in limit.bytes().enumerate() {
        let minimum = if index == 0 { b'1' } else { b'0' };
        if digit > minimum {
            choices.push(format!(
                "{}[{}-{}][0-9]{{{}}}",
                &limit[..index],
                char::from(minimum),
                char::from(digit - 1),
                limit.len() - index - 1,
            ));
        }
    }
    choices.push(limit);
    schemars::json_schema!({ "type": "string", "pattern": format!("^({})$", choices.join("|")) })
}

fn count_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "integer", "minimum": 0, "maximum": MAX_JSON_INTEGER })
}
