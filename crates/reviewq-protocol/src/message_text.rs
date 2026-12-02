//! A message a person or an agent sends to a session, and its limit.

use serde::{Deserialize, Deserializer, Serialize, de};

/// The most Unicode scalar values one message holds.
const MAX_MESSAGE_CHARACTERS: usize = 12_000;

/// Exact message text bounded in Unicode scalar values.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct MessageText(#[schemars(schema_with = "message_text_schema")] Box<str>);

impl MessageText {
    pub fn new(value: impl Into<Box<str>>) -> Option<Self> {
        let value = value.into();
        (!value.is_empty()
            && value.chars().take(MAX_MESSAGE_CHARACTERS + 1).count() <= MAX_MESSAGE_CHARACTERS)
            .then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for MessageText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(Box::<str>::deserialize(deserializer)?).ok_or_else(|| {
            de::Error::custom("message must contain 1 to 12000 Unicode scalar values")
        })
    }
}

fn message_text_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "pattern": format!(r"^[^\ud800-\udfff]{{1,{MAX_MESSAGE_CHARACTERS}}}$"),
    })
}
