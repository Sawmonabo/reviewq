//! Every ID a provider issues, once.

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, de};

use super::InvalidId;
use super::numbers::positive_decimal_schema;
use crate::number_id;

/// Most digits of a GitLab note ID: a positive 64-bit number has at most 19.
const MAX_NOTE_ID_DIGITS: usize = 19;

number_id!(
    /// A positive GitLab project identity.
    ProjectId,
    1,
    "positive_decimal_schema"
);
number_id!(
    /// A positive merge request IID within its GitLab project.
    MergeRequestIid,
    1,
    "positive_decimal_schema"
);
number_id!(
    /// A positive upstream numeric identity in a compact projection.
    UpstreamIdDto,
    1,
    "positive_decimal_schema"
);

/// A GitLab note ID on the merge request: its decimal digits, without a leading zero,
/// such as `123456`. Only its shape is checked.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct NoteId(#[schemars(schema_with = "note_id_schema")] Box<str>);

impl NoteId {
    /// The note ID this text spells, or `InvalidId`.
    pub fn new(value: &str) -> Result<Self, InvalidId> {
        if valid_note_id(value) {
            Ok(Self(value.into()))
        } else {
            Err(InvalidId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for NoteId {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str(self.as_str())
    }
}

impl FromStr for NoteId {
    type Err = InvalidId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for NoteId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Box::<str>::deserialize(deserializer)?;
        Self::new(&value).map_err(|_| de::Error::custom("invalid NoteId"))
    }
}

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

/// One to `MAX_NOTE_ID_DIGITS` ASCII digits without a leading zero, the strings
/// `REPLY_TO_NOTE_PATTERN` accepts apart from the empty one.
pub(crate) fn valid_note_id(value: &str) -> bool {
    (1..=MAX_NOTE_ID_DIGITS).contains(&value.len())
        && !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn note_id_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "pattern": "^[1-9][0-9]{0,18}$",
    })
}
