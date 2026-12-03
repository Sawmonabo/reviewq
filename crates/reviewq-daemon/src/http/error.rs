//! The one error reply: each error's status, body and `Retry-After`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_protocol::reply::{ErrorBody, ErrorCode, Failure};
use reviewq_protocol::tools::field_errors::{FieldError, bounded_field_errors};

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
            Self::InvalidFields(errors) => {
                let (status, mut failure) = failure(Error::InvalidRequest);
                failure.field_errors = Some(bounded_field_errors(errors.into_iter().collect()));
                (status, Json(failure)).into_response()
            }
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
                failure.tool_text = Some(sentence.to_owned());
                (status, Json(failure)).into_response()
            }
        }
    }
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
            field_errors: None,
            tool_text: None,
        },
    )
}

/// The `Retry-After` header for a reply that fails with `error`: whole seconds, rounded up,
/// when the Git host or the issue tracker named how long ReviewQ must wait.
pub(super) fn retry_after(error: &Error) -> Option<HeaderValue> {
    let wait = error.retry_after()?;
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    Some(HeaderValue::from(seconds.max(1)))
}

/// The common `409` conflict reply, carrying `message` in place of the generic text.
fn refused(message: String) -> (StatusCode, Failure) {
    let (status, mut failure) = failure(Error::Conflict);
    failure.error.message = message;
    (status, failure)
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

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;
    use reviewq_core::Error;
    use reviewq_protocol::tools::field_errors::FieldError;

    use super::ApiError;

    /// Every kind of failure body is the one shape: `error`, then `cursor`, then the one part
    /// that kind carries, and no key for a part it does not.
    #[tokio::test]
    async fn every_failure_body_is_the_one_shape() {
        let bodies = [
            (
                Error::NotFound,
                r#"{"error":{"code":"not_found","message":"Resource not found.","retryable":false},"cursor":null}"#,
            ),
            (
                Error::Ambiguous(vec!["review-1".into(), "review-2".into()]),
                r#"{"error":{"code":"conflict","message":"Resource conflict.","retryable":false},"cursor":null,"candidates":["review-1","review-2"]}"#,
            ),
            (
                Error::InvalidFields(vec![FieldError::new("/title", "Write a title.")]),
                r#"{"error":{"code":"invalid_request","message":"Invalid request.","retryable":false},"cursor":null,"fieldErrors":[{"path":"/title","message":"Write a title."}]}"#,
            ),
            (
                Error::Unanswered("Call the tool again."),
                r#"{"error":{"code":"busy","message":"Call the tool again.","retryable":true},"cursor":null,"toolText":"Call the tool again."}"#,
            ),
        ];
        for (error, expected) in bodies {
            let reply = ApiError::from(error).into_response();
            let body = axum::body::to_bytes(reply.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(std::str::from_utf8(&body).unwrap(), expected);
        }
    }
}
