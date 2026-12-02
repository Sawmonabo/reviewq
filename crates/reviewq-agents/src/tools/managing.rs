//! The managing tools' own shaping: list and page sizes, and the reply to an ambiguous target.

use reviewq_core::Error;
use serde_json::{Value, json};

/// Findings per page when the call names no limit; a finding with its full text can run to
/// about 40 KiB, so a default page stays near the size of a transcript page.
pub const DEFAULT_FINDINGS: u16 = 10;
/// Report versions per page when the call names no limit.
pub const DEFAULT_VERSIONS: u16 = 10;
/// Reviews or runs per list when the call names no limit, and the most it may ask for.
const LIST_SIZE: u16 = 25;
/// The most findings or versions one page may ask for.
const MAX_PAGE: u16 = 25;

/// The reply to a target that names more than one review: the reviews' addresses to choose from.
pub fn alternatives(urls: Vec<String>) -> Value {
    json!({"state":"ambiguous", "choices": urls})
}

/// The size of a list of reviews or runs: `value`, or `LIST_SIZE` when the call names none.
/// `InvalidRequest` outside 1 to `LIST_SIZE`.
pub fn list_limit(value: Option<u16>) -> Result<u16, Error> {
    let value = value.unwrap_or(LIST_SIZE);
    (1..=LIST_SIZE)
        .contains(&value)
        .then_some(value)
        .ok_or(Error::InvalidRequest)
}

/// The size of a page of findings or versions: `limit`, or `default` when the call names none.
/// `InvalidRequest` outside 1 to `MAX_PAGE`.
pub fn page_limit(limit: Option<u16>, default: u16) -> Result<u16, Error> {
    let limit = limit.unwrap_or(default);
    (1..=MAX_PAGE)
        .contains(&limit)
        .then_some(limit)
        .ok_or(Error::InvalidRequest)
}
