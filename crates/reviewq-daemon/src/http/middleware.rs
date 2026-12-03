//! What runs around every request: the start-up gate, then the Host, Origin and page address
//! checks and the headers every reply carries.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use tokio::sync::watch;

use super::ApiState;
use super::error::ApiError;
use crate::startup::StartupState;

pub(super) async fn starting(
    State(startup): State<watch::Receiver<StartupState>>,
    request: Request,
    next: Next,
) -> Response {
    if *startup.borrow() != StartupState::Operational
        && (request.method() != axum::http::Method::GET || request.uri().path() != "/api/v1/status")
    {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            [(header::CACHE_CONTROL, "no-store")],
            "ReviewQ is starting.",
        )
            .into_response();
    }
    next.run(request).await
}

pub(super) async fn checks(
    State(entry): State<Arc<ApiState>>,
    request: Request,
    next: Next,
) -> Response {
    if !entry.auth.allowed_host(request.headers()) {
        return ApiError::from(Error::Forbidden).into_response();
    }
    if let Some(target) =
        entry
            .auth
            .page_elsewhere(request.method(), request.uri(), request.headers())
    {
        return match HeaderValue::try_from(target) {
            Ok(location) => (
                axum::http::StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, location)],
            )
                .into_response(),
            Err(_) => ApiError::from(Error::Forbidden).into_response(),
        };
    }
    let private = request.uri().path().starts_with("/api/") || request.uri().path() == "/mcp";
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    if private {
        headers.insert(
            "cross-origin-resource-policy",
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
    }
    if private
        || headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"text/html"))
    {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}
