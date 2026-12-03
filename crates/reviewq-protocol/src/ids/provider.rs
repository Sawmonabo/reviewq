//! Every ID a provider issues, once: text that only its provider makes and reads, ordered
//! shorter first and then byte by byte, and hashed into a stored digest the way a number was.

use super::InvalidId;
use super::numbers::read_decimal;

/// Makes a provider ID: a newtype over `Box<str>` of 1 to 255 bytes of `A-Z`, `a-z`, `0-9`, `-`,
/// `.`, `_` and `~`, other than `.` and `..`, written on the wire as its text and refused while
/// a body is decoded when it breaks that shape.
macro_rules! provider_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, schemars::JsonSchema)]
        #[serde(transparent)]
        pub struct $name(#[schemars(schema_with = "provider_id_schema")] Box<str>);

        impl $name {
            /// The ID this text spells, or `InvalidId` when it breaks the shape.
            pub fn new(value: &str) -> Result<Self, InvalidId> {
                if valid_id(value) {
                    Ok(Self(value.into()))
                } else {
                    Err(InvalidId)
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Hands `update` the bytes a stored digest takes for this ID (`hash_input`).
            pub fn hash_input(&self, update: impl FnMut(&[u8])) {
                hash_input(&self.0, update);
            }
        }

        impl Ord for $name {
            /// The shorter text first, then byte by byte: numeric order for decimal IDs without
            /// a leading zero.
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.0
                    .len()
                    .cmp(&other.0.len())
                    .then_with(|| self.0.as_bytes().cmp(other.0.as_bytes()))
            }
        }

        impl PartialOrd for $name {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                output.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = InvalidId;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <Box<str> as serde::Deserialize>::deserialize(deserializer)?;
                Self::new(&value)
                    .map_err(|_| serde::de::Error::custom(concat!("invalid ", stringify!($name))))
            }
        }
    };
}

/// Longest provider ID, in bytes.
const MAX_ID_BYTES: usize = 255;
/// The byte a digest takes before an ID that is not such a number. No number's eight bytes
/// start with it: 10^19 starts with `0x8A`.
const TEXT_MARKER: u8 = 0xFF;

provider_id!(
    /// A positive project identity on the Git host.
    ProjectId
);
provider_id!(
    /// A positive merge request IID within its project on the Git host.
    MergeRequestIid
);
provider_id!(
    /// A merge request's own ID across its Git host.
    MergeRequestId
);
provider_id!(
    /// A user of the Git host.
    UserId
);
provider_id!(
    /// A note ID on a merge request.
    NoteId
);
provider_id!(
    /// An approval rule of a merge request.
    ApprovalRuleId
);
provider_id!(
    /// A board of the issue tracker.
    BoardId
);
provider_id!(
    /// A sprint of an issue tracker board.
    SprintId
);
provider_id!(
    /// A status of the issue tracker.
    StatusId
);
provider_id!(
    /// A saved filter of the issue tracker.
    FilterId
);
provider_id!(
    /// An issue's own ID in the issue tracker.
    IssueId
);
provider_id!(
    /// A comment on an issue of the issue tracker.
    CommentId
);

/// How an agent types a note ID of a Git host, which the agent's tools check. Patterns have no
/// anchors.
#[derive(Clone, Copy, Debug)]
pub struct IdForm {
    /// The pattern of a single note ID, as a reply names it.
    pub pattern: &'static str,
    /// One note ID, shown in a description and a hint.
    pub example: &'static str,
    /// The words a refused note ID is answered with.
    pub hint: &'static str,
    /// Exactly the texts the Git host keeps as note IDs.
    pub exact: &'static str,
    /// What a list of original note IDs is described as.
    pub description: &'static str,
}

/// 1 to `MAX_ID_BYTES` bytes of `A-Z`, `a-z`, `0-9`, `-`, `.`, `_` and `~`: RFC 3986's
/// unreserved characters, so an ID needs no escaping in a query value. Exactly `.` and `..`
/// are refused: a URL builder drops or resolves such a path segment.
fn valid_id(value: &str) -> bool {
    !matches!(value, "." | "..")
        && (1..=MAX_ID_BYTES).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
}

/// A decimal of 1 to 19 digits with no leading zero is the number's eight big-endian bytes, as
/// a digest took a number's ID before IDs were text. Any other text is `TEXT_MARKER`, its length
/// in eight big-endian bytes, then its bytes.
fn hash_input(value: &str, mut update: impl FnMut(&[u8])) {
    match read_decimal(value) {
        Some(number) => update(&number.to_be_bytes()),
        None => {
            update(&[TEXT_MARKER]);
            update(&(value.len() as u64).to_be_bytes());
            update(value.as_bytes());
        }
    }
}

fn provider_id_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": "^[A-Za-z0-9._~-]{1,255}$" })
}
