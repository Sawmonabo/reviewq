use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_protocol::reply::{ErrorBody, ErrorCode, Failure};
use reviewq_protocol::tools::field_errors::{FieldError, bounded_field_errors};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(super) enum ApiError {
    Application(Error),
    // The proof gate rejected the request before performing the operation.
    BrowserProofRejected,
    // The tool input broke these schema or value rules; the agent corrects them in its turn.
    // The list is uncapped, from the validator or the app alike, and is capped once where the
    // reply is written.
    InvalidFields(Vec<FieldError>),
    // The operation was refused before anything changed, for a reason the person reads: a
    // `409` with that sentence as the error message.
    Refused(String),
    // A tool call that did not start, or did not finish, within its tool deadline. The model
    // reads the sentence alone, on either door, so a bridge reply carries it as `toolText`.
    Unanswered(&'static str),
}

pub(super) struct ApiPath<T>(pub(super) T);
pub(super) struct ApiQuery<T>(pub(super) T);
pub(super) struct ApiBytes(pub(super) Bytes);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Path::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| Error::InvalidRequest.into())
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| Error::InvalidRequest.into())
    }
}

impl<S: Send + Sync> FromRequest<S> for ApiBytes {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Bytes::from_request(request, state)
            .await
            .map(Self)
            .map_err(|error| {
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    Error::PayloadTooLarge
                } else {
                    Error::InvalidRequest
                }
                .into()
            })
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::InvalidFields(errors) => Self::InvalidFields(errors),
            Error::Unanswered(sentence) => Self::Unanswered(sentence),
            error => Self::Application(error),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Application(error) => {
                let wait = retry_after(&error);
                let (status, failure) = failure(error);
                let mut response = (status, Json(failure)).into_response();
                if let Some(wait) = wait {
                    response.headers_mut().insert(header::RETRY_AFTER, wait);
                }
                response
            }
            Self::InvalidFields(errors) => field_errors(Error::InvalidRequest, &capped(errors)),
            Self::Refused(message) => {
                let (status, failure) = refused(message);
                (status, Json(failure)).into_response()
            }
            Self::BrowserProofRejected => {
                let (status, failure) = failure(Error::Forbidden);
                (status, [("x-reviewq-csrf-rejected", "1")], Json(failure)).into_response()
            }
            Self::Unanswered(sentence) => {
                let (status, mut failure) = failure(Error::Busy);
                failure.error.message = sentence.to_owned();
                let body = serde_json::json!({
                    "cursor": failure.cursor,
                    "error": failure.error,
                    "toolText": sentence,
                });
                (status, Json(body)).into_response()
            }
        }
    }
}

fn field_errors(error: Error, errors: &[FieldError]) -> Response {
    let (status, failure) = failure(error);
    let body = serde_json::json!({
        "cursor": failure.cursor,
        "error": failure.error,
        "fieldErrors": errors,
    });
    (status, Json(body)).into_response()
}

/// The text of an MCP tool error, which the model reads to correct its call: for refused
/// fields, `field_error_text` of the errors capped as the HTTP reply caps them; for any other
/// failure, the protocol's error object as JSON.
pub(super) fn tool_error_text(error: ApiError) -> String {
    let (_status, failure) = match error {
        ApiError::InvalidFields(errors) => return field_error_text(&capped(errors)),
        ApiError::Application(error) => failure(error),
        ApiError::BrowserProofRejected => failure(Error::Forbidden),
        ApiError::Refused(message) => refused(message),
        ApiError::Unanswered(sentence) => return sentence.to_owned(),
    };
    serde_json::to_string(&failure.error).unwrap_or(failure.error.message)
}

/// The text a model reads when a tool call fails with `error`, the text the MCP server gives for
/// it. The Claude bridge uses it for a call it refuses before sending, such as one too large.
pub fn refusal_text(error: Error) -> String {
    tool_error_text(error.into())
}

/// The text a model reads for a refused reviewing or management tool call that arrived as a tool
/// route's error reply, which is how the Claude bridge receives it. It is the text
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

/// Caps a refusal's field errors exactly once, whether they came from the protocol's validator
/// or from the app: at most `MAX_FIELD_ERRORS` in field order, then one entry that counts the
/// rest.
fn capped(errors: Vec<FieldError>) -> Vec<FieldError> {
    bounded_field_errors(errors.into_iter().collect())
}

/// The common `409` conflict reply, carrying `message` in place of the generic text.
fn refused(message: String) -> (StatusCode, Failure) {
    let (status, mut failure) = failure(Error::Conflict);
    failure.error.message = message;
    (status, failure)
}

pub(super) fn failure(error: Error) -> (StatusCode, Failure) {
    let body = ErrorBody::from(&error);
    let candidates = match error {
        Error::Ambiguous(candidates) => Some(candidates),
        _ => None,
    };
    (
        status(body.code),
        Failure {
            cursor: None,
            error: body,
            candidates,
        },
    )
}

/// The `Retry-After` header for a reply that fails with `error`: whole seconds, rounded up,
/// when GitLab or Jira named how long ReviewQ must wait.
pub(super) fn retry_after(error: &Error) -> Option<HeaderValue> {
    let wait = error.retry_after()?;
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    Some(HeaderValue::from(seconds.max(1)))
}

/// The reply status of each code: every code has one.
fn status(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
        ErrorCode::TicketUnverified => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Conflict
        | ErrorCode::StaleRevision
        | ErrorCode::IdempotencyConflict
        | ErrorCode::CursorExpired => StatusCode::CONFLICT,
        ErrorCode::PreconditionFailed | ErrorCode::OutdatedTool | ErrorCode::NotConnected => {
            StatusCode::PRECONDITION_FAILED
        }
        ErrorCode::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::RangeNotSatisfiable => StatusCode::RANGE_NOT_SATISFIABLE,
        ErrorCode::Busy => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Expired => StatusCode::GONE,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
