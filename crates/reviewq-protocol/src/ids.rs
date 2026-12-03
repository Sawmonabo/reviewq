//! Every text ID once, checked when it is made and when a body that carries it is decoded.

use std::borrow::Cow;
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use reviewq_utils::text::bounded_line;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

pub mod numbers;
pub mod provider;

/// Makes a text ID: a checked newtype over `Box<str>`, or over the text type given last, that
/// serializes as its text and refuses a bad text while a body is decoded.
macro_rules! text_id {
    ($(#[$doc:meta])* $name:ident, $check:expr, $schema:literal) => {
        text_id!($(#[$doc])* $name, $check, $schema, Box<str>);
    };
    ($(#[$doc:meta])* $name:ident, $check:expr, $schema:literal, $text:ty) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, schemars::JsonSchema)]
        #[serde(transparent)]
        pub struct $name(#[schemars(schema_with = $schema)] $text);

        impl $name {
            /// The ID this text names, or `InvalidId` when the text breaks the ID's rule.
            pub fn new(value: &str) -> Result<Self, InvalidId> {
                if ($check)(value) {
                    Ok(Self(value.to_owned().into()))
                } else {
                    Err(InvalidId)
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Display for $name {
            fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
                output.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = InvalidId;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = Box::<str>::deserialize(deserializer)?;
                Self::new(&value)
                    .map_err(|_| de::Error::custom(concat!("invalid ", stringify!($name))))
            }
        }
    };
}

/// Longest opaque ID, in bytes.
const MAX_ID_BYTES: usize = 512;
/// Longest Git hosting discussion ID a batch or an assessment names.
pub(crate) const MAX_DISCUSSION_ID_BYTES: usize = 256;
/// Longest provider ID, in bytes.
const MAX_PROVIDER_ID_BYTES: usize = 32;
/// Longest cursor token, in bytes.
const MAX_CURSOR_BYTES: usize = 8192;
/// The largest finding number, the most nine digits hold: `F-999999999`.
const MAX_FINDING_NUMBER: u32 = 999_999_999;
/// Longest finding ID: `F-` and the nine digits of the largest number, 999,999,999.
const MAX_FINDING_ID_CHARS: usize = 11;
/// The schema pattern of a finding ID, which field errors name in plain words. It matches what
/// `FindingId::from_str` accepts: `F-01` to `F-09`, then 10 up to 999,999,999 without a leading
/// zero.
pub(crate) const FINDING_ID_PATTERN: &str = "^F-(0[1-9]|[1-9][0-9]{1,8})$";
/// The schema pattern of a full Git SHA, which field errors name in plain words.
pub(crate) const GIT_SHA_PATTERN: &str = "^([0-9A-Fa-f]{40}|[0-9A-Fa-f]{64})$";

text_id!(
    /// One opaque, path-safe ReviewQ review ID.
    ReviewId,
    path_segment,
    "review_id_schema"
);
text_id!(
    /// A registered run identifier.
    RunId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The verified session key within a run.
    SessionKey,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The session identifier an agent issues.
    AgentSessionId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The client-provided stable retry key.
    SubmissionId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// An independently authorized publication action.
    ActionId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The service receipt identifying one published report version.
    ReceiptId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// SHA-256 of exact report bytes.
    ReportHash,
    |value: &str| lowercase_hex(value, 64),
    "report_hash_schema"
);
text_id!(
    /// An issue key of the issue tracker.
    TicketKey,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// A public notification identity.
    NotificationId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The stable identity of a retained message in a registered session.
    MessageId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The service-issued UUID of one durable outbox row.
    DeliveryId,
    canonical_uuid,
    "uuid_schema"
);
text_id!(
    /// An agent's turn in a scoped source.
    TurnId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// An agent's user input ID used in delivery proof.
    InputId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// An opaque review-bound patch revision, independent of its content hash.
    PatchRevision,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// A file identity at a specified patch revision.
    FileId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// A signed handle for a displayed review checkpoint.
    CheckpointId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// A generation independent of the global event journal.
    TranscriptGeneration,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// A visible source entry's identity.
    TranscriptItemId,
    opaque_id,
    "opaque_schema"
);
text_id!(
    /// The public ID carried by a resource invalidation, interpreted by its kind.
    ResourceId,
    opaque_id,
    "opaque_schema"
);
// The doc's token is the Git hosting provider's name, which a tool schema fills in.
text_id!(
    /// A {git_hosting} discussion ID of a selected-thread batch.
    DiscussionId,
    |value: &str| bounded_line(value, MAX_DISCUSSION_ID_BYTES),
    "discussion_id_schema"
);
text_id!(
    /// An opaque keyset continuation for list resources.
    PageCursor,
    |value: &str| bounded_line(value, MAX_CURSOR_BYTES),
    "cursor_token_schema"
);
text_id!(
    /// An opaque continuation for one bounded history source.
    TranscriptCursor,
    |value: &str| bounded_line(value, MAX_CURSOR_BYTES),
    "cursor_token_schema"
);
text_id!(
    /// The strong quoted SHA-256 ETag of a complete patch.
    PatchETag,
    valid_etag,
    "etag_schema"
);

/// An ID or counter is outside its supported representation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidId;

impl Display for InvalidId {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str("invalid identity or counter")
    }
}

impl std::error::Error for InvalidId {}

impl ReportHash {
    /// Formats a verified SHA-256 digest in the canonical hexadecimal representation.
    pub fn from_sha256(digest: [u8; 32]) -> Self {
        Self(data_encoding::HEXLOWER.encode(&digest).into_boxed_str())
    }
}

/// A full SHA-1 or SHA-256 Git object name.
///
/// Either case is accepted and the name is kept in lowercase.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
#[schemars(description = "A full SHA-1 or SHA-256 Git object name.")]
pub struct GitSha(#[schemars(schema_with = "git_sha_schema")] Box<str>);

impl GitSha {
    /// The object name this text spells, lowercased, or `InvalidId`.
    pub fn new(value: &str) -> Result<Self, InvalidId> {
        if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(InvalidId);
        }
        Ok(Self(value.to_ascii_lowercase().into_boxed_str()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for GitSha {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str(self.as_str())
    }
}

impl FromStr for GitSha {
    type Err = InvalidId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl TryFrom<&str> for GitSha {
    type Error = InvalidId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for GitSha {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Box::<str>::deserialize(deserializer)?;
        Self::new(&value).map_err(|_| de::Error::custom("invalid GitSha"))
    }
}

text_id!(
    /// The ID a provider declares, unique across agents, Git hosts and issue trackers: 1 to 32
    /// bytes of lowercase letters, digits and `-`.
    ProviderId,
    provider_id,
    "provider_id_schema",
    Cow<'static, str>
);

impl ProviderId {
    /// The ID a provider declares in its code, kept without a copy, so a `static` or `const`
    /// can hold it and a clone allocates nothing.
    ///
    /// # Panics
    ///
    /// When `value` breaks the ID's rule. In a `static` or `const` that stops the build.
    pub const fn from_static(value: &'static str) -> Self {
        assert!(
            provider_id(value),
            "A provider ID is 1 to 32 bytes of a-z, 0-9 and -."
        );
        Self(Cow::Borrowed(value))
    }
}

/// A finding's ID within its run: `F-01`, `F-02`, … `F-100`, up to `F-999999999`. The store
/// assigns the next unused number per run and never reuses one. IDs order by number, so
/// `F-99` sorts before `F-100`. On the wire it is the text `Display` writes.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FindingId(u32);

impl FindingId {
    /// The first ID of a run.
    pub const FIRST: Self = Self(1);

    /// The ID with this number. Fails for zero and past 999,999,999.
    pub fn new(number: u32) -> Result<Self, InvalidId> {
        if !(1..=MAX_FINDING_NUMBER).contains(&number) {
            return Err(InvalidId);
        }
        Ok(Self(number))
    }

    pub const fn number(self) -> u32 {
        self.0
    }

    /// The ID after this one, or `None` past `F-999999999`.
    pub fn next(self) -> Option<Self> {
        Self::new(self.0 + 1).ok()
    }
}

impl Display for FindingId {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        write!(output, "F-{:02}", self.0)
    }
}

impl FromStr for FindingId {
    type Err = InvalidId;

    /// Accepts only the canonical form `Display` writes: `F-` and two to nine digits with no
    /// extra leading zero, `FINDING_ID_PATTERN`. `F-1`, `F-00`, `F-001` and `F-1000000000` fail.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let digits = value.strip_prefix("F-").ok_or(InvalidId)?;
        if digits.len() < 2
            || (digits.len() > 2 && digits.starts_with('0'))
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(InvalidId);
        }
        Self::new(digits.parse().map_err(|_| InvalidId)?)
    }
}

impl TryFrom<&str> for FindingId {
    type Error = InvalidId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl Serialize for FindingId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for FindingId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Box::<str>::deserialize(deserializer)?;
        value
            .parse()
            .map_err(|_| de::Error::custom("invalid FindingId"))
    }
}

impl schemars::JsonSchema for FindingId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "FindingId".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        concat!(module_path!(), "::FindingId").into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": FINDING_ID_PATTERN,
            "maxLength": MAX_FINDING_ID_CHARS,
            "description": "A report finding ID: `F-` and the finding's number, written with at least two digits and\nno other leading zero, such as `F-01` or `F-100`.",
        })
    }
}

fn opaque_id(value: &str) -> bool {
    bounded_line(value, MAX_ID_BYTES)
}

fn path_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Whether `value` is exactly `length` lowercase hexadecimal digits.
pub fn lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(is_lowercase_hex)
}

fn is_lowercase_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                is_lowercase_hex(byte)
            }
        })
}

/// Whether `value` is 1 to 32 bytes of `a-z`, `0-9` and `-`; `const` so that
/// [`ProviderId::from_static`] checks a declared ID while the build runs.
const fn provider_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PROVIDER_ID_BYTES {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if !matches!(bytes[index], b'a'..=b'z' | b'0'..=b'9' | b'-') {
            return false;
        }
        index += 1;
    }
    true
}

fn valid_etag(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .is_some_and(|digest| lowercase_hex(digest, 64))
}

fn opaque_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    bounded_text_schema(MAX_ID_BYTES)
}

fn report_hash_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type": "string", "pattern": "^[0-9a-f]{64}$"})
}

fn uuid_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
    })
}

fn discussion_id_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    bounded_text_schema(MAX_DISCUSSION_ID_BYTES)
}

fn cursor_token_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    bounded_text_schema(MAX_CURSOR_BYTES)
}

fn bounded_text_schema(max_bytes: usize) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "pattern": r"^[^\u0000-\u001f\u007f-\u009f\ud800-\udfff]+$",
        "maxUtf8Bytes": max_bytes,
    })
}

fn review_id_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": "^[A-Za-z0-9_-]{1,512}$" })
}

fn git_sha_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": GIT_SHA_PATTERN })
}

/// A full Git SHA, or null where the revision is unknown.
pub(crate) fn nullable_git_sha_schema(
    generator: &mut schemars::SchemaGenerator,
) -> schemars::Schema {
    let mut schema = git_sha_schema(generator);
    schema.insert("type".into(), serde_json::json!(["string", "null"]));
    schema
}

fn provider_id_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": "^[a-z0-9-]{1,32}$" })
}

fn etag_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": r#"^"[0-9a-f]{64}"$"# })
}
