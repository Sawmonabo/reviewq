//! The agent tools' own code: reading a call's arguments, the texts a model reads when a call
//! fails, and each tool group's calls.

use std::str::FromStr;

use reviewq_core::Error;
use reviewq_protocol::reply::ErrorBody;
use reviewq_protocol::tools::field_errors::{FieldError, bounded_field_errors};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

mod draft_cursor;
pub(crate) mod managing;
pub mod reviewing;

/// A tool's input as its argument type. Fails with `InvalidRequest` when the input does not
/// read as that type.
pub(crate) fn arguments<T: DeserializeOwned>(object: Map<String, Value>) -> Result<T, Error> {
    serde_json::from_value(Value::Object(object)).map_err(|_| Error::InvalidRequest)
}

/// The text a model reads when a tool call fails with `error`: for refused fields,
/// `field_error_text` of the errors capped as the HTTP reply caps them; for a call that did not
/// start or finish in time, its sentence alone; for any other failure, the protocol's error
/// object as JSON. The MCP server gives it, and an agent plugin's bridge for a call it refuses
/// before sending, such as one too large.
pub fn tool_error_text(error: Error) -> String {
    match error {
        Error::InvalidFields(errors) => field_error_text(&capped(errors)),
        Error::Unanswered(sentence) => sentence.to_owned(),
        error => {
            let body = ErrorBody::from(&error);
            serde_json::to_string(&body).unwrap_or(body.message)
        }
    }
}

/// The text a model reads for a refused reviewing or management tool call that arrived as a tool
/// route's error reply, which is how an agent plugin's bridge receives it. It is the text
/// `tool_error_text` gives the MCP server for the same refusal. `None` when `body` is not the
/// common error reply.
pub fn tool_refusal_text(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Refusal {
        error: Value,
        field_errors: Option<Vec<FieldError>>,
        tool_text: Option<String>,
    }
    let refusal: Refusal = serde_json::from_slice(body).ok()?;
    match (refusal.tool_text, refusal.field_errors) {
        (Some(text), _) => Some(text),
        (None, Some(errors)) => Some(field_error_text(&errors)),
        (None, None) => serde_json::to_string(&refusal.error).ok(),
    }
}

/// Refused fields as the model reads them: one line per error, `path: message`, after a line
/// that asks for the fields to be corrected. A refusal whose errors are all at the root names
/// no field, so its messages stand alone, one per line, without that first line. `errors` is
/// the list as a reply carries it, already capped.
pub fn field_error_text(errors: &[FieldError]) -> String {
    let mut lines = Vec::with_capacity(errors.len() + 1);
    if errors.is_empty() || errors.iter().any(|error| !error.path.is_empty()) {
        lines.push(format!(
            "{} Correct these fields and call again.",
            Error::InvalidFields(Vec::new())
        ));
    }
    lines.extend(errors.iter().map(|error| {
        if error.path.is_empty() {
            error.message.clone()
        } else {
            format!("{}: {}", error.path, error.message)
        }
    }));
    lines.join("\n")
}

/// `value` as the ID, hash or other text type a call's argument names. `InvalidRequest` when
/// it is not one.
pub(crate) fn parse<T: FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}

/// Caps a refusal's field errors exactly once, whether they came from the protocol's validator
/// or from the app: at most `MAX_FIELD_ERRORS` in field order, then one entry that counts the
/// rest.
fn capped(errors: Vec<FieldError>) -> Vec<FieldError> {
    bounded_field_errors(errors.into_iter().collect())
}
