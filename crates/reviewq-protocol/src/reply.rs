//! The reply envelope every JSON route answers with.

use serde::{Deserialize, Serialize};

use crate::ids::PageCursor;
use crate::ids::numbers::EventCursor;
use crate::tools::field_errors::FieldError;

/// The resource and event head from the same authorized snapshot.
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Success<T> {
    pub data: T,
    pub cursor: EventCursor,
}

/// A bounded compact list with a required nullable keyset continuation.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "{T}Page")]
pub struct Page<T> {
    #[schemars(length(max = 100))]
    items: Vec<T>,
    next_cursor: Option<PageCursor>,
}

impl<T> Page<T> {
    pub fn new(items: Vec<T>, next_cursor: Option<PageCursor>) -> Option<Self> {
        (items.len() <= 100).then_some(Self { items, next_cursor })
    }
}

/// The error envelope for a rejected JSON operation. At most one of `candidates`,
/// `fieldErrors` and `toolText` is set, and each is written only when set.
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub error: ErrorBody,
    pub cursor: Option<EventCursor>,
    /// The reviews a link target could mean, when it named more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<String>>,
    /// The tool input's refused fields, capped where the reply is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_errors: Option<Vec<FieldError>>,
    /// The sentence a model reads alone as the tool's text, for a call that did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_text: Option<String>,
}

/// A safe error projection suitable for the requesting client.
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

/// Stable error codes for the public JSON envelope.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    TicketUnverified,
    InvalidRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    StaleRevision,
    IdempotencyConflict,
    CursorExpired,
    PreconditionFailed,
    // Settings hold no Git hosting token.
    NotConnected,
    // A launch that did not start within a day of entering ReviewQ's line.
    Expired,
    // A call from an agent session that still holds the tools of an earlier ReviewQ plugin.
    OutdatedTool,
    PayloadTooLarge,
    RangeNotSatisfiable,
    Busy,
    Unavailable,
    Internal,
}
