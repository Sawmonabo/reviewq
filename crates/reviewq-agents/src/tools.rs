//! The agent tools' own code: reading a call's arguments, and the pieces of each tool group
//! that need nothing but core and the protocol.

use reviewq_core::Error;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

pub mod draft_cursor;
pub mod managing;

/// A tool's input as its argument type. Fails with `InvalidRequest` when the input does not
/// read as that type.
pub fn arguments<T: DeserializeOwned>(object: Map<String, Value>) -> Result<T, Error> {
    serde_json::from_value(Value::Object(object)).map_err(|_| Error::InvalidRequest)
}
