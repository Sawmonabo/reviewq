//! What runs around every request: the signing of control requests, the start-up gate, then
//! the Host, Origin and page address checks and the headers every reply carries.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use reviewq_core::Error;
use reviewq_protocol::control::ControlRoute;
use tokio::sync::watch;

use super::ApiState;
use super::auth::Verified;
use super::error::{ApiError, failure};
use crate::endpoint::signature::{ControlRequest, PROOF};
use crate::startup::StartupState;

/// How long a control request's body may take to arrive, as for every other request.
const BODY_TIME: Duration = Duration::from_secs(30);
/// The limits of a control request to a path no route declares.
const UNDECLARED: ControlRoute = ControlRoute {
    method: "",
    path: "",
    body_limit: 64 * 1024,
    reply_limit: 8 * 1024,
};
/// The paths a start-up check reads before the service is operational.
const STARTING_PATHS: [&str; 2] = ["/api/v1/status", "/api/v1/status/queue"];

/// What the signing layer reads: the service, and each control route it declares, the
/// service's own and each agent's.
pub(super) struct Signing {
    pub(super) entry: Arc<ApiState>,
    pub(super) routes: Vec<ControlRoute>,
}

impl Signing {
    /// The declaration of the route that answers `method` at `path`.
    fn route(&self, method: &Method, path: &str) -> ControlRoute {
        let Some(path) = path.strip_prefix("/api/v1") else {
            return UNDECLARED;
        };
        self.routes
            .iter()
            .find(|route| route.method == method.as_str() && matches(route.path, path))
            .copied()
            .unwrap_or(UNDECLARED)
    }
}

/// Verifies every request that carries a control proof, and signs its reply, whatever answers
/// it. The body is read up to the route's declared limit, and a request whose proof does not
/// hold is refused unsigned, so the service never signs for a stranger. A verified request
/// is answered `Busy`, signed, when too many nonces are held. A reply past the route's limit
/// is answered as an internal error.
pub(super) async fn signing(
    State(signing): State<Arc<Signing>>,
    request: Request,
    next: Next,
) -> Response {
    if !request.headers().contains_key(PROOF) {
        return next.run(request).await;
    }
    let route = signing.route(request.method(), request.uri().path());
    let (mut parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(BODY_TIME, read(body, route.body_limit)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => return ApiError::from(error).into_response(),
        Err(_) => return ApiError::from(Error::InvalidRequest).into_response(),
    };
    let Some(target) = parts
        .uri
        .path_and_query()
        .map(|target| target.as_str().to_owned())
    else {
        return ApiError::from(Error::InvalidRequest).into_response();
    };
    let method = parts.method.as_str().to_owned();
    let auth = &signing.entry.auth;
    let proof = match auth.verify_control(&method, &target, &parts.headers, &bytes) {
        Ok(proof) => proof,
        Err(error) => return ApiError::from(error).into_response(),
    };
    let response = match auth.hold(&proof) {
        Ok(()) => {
            parts.extensions.insert(Verified);
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Err(Error::Unauthorized) => return ApiError::from(Error::Unauthorized).into_response(),
        Err(error) => ApiError::from(error).into_response(),
    };
    sign(&signing.entry, &proof, response, route.reply_limit).await
}

pub(super) async fn starting(
    State(startup): State<watch::Receiver<StartupState>>,
    request: Request,
    next: Next,
) -> Response {
    if *startup.borrow() != StartupState::Operational
        && (request.method() != Method::GET || !STARTING_PATHS.contains(&request.uri().path()))
    {
        if request.headers().contains_key(PROOF) {
            let (status, mut failure) = failure(Error::Unavailable);
            failure.error.message = "ReviewQ is starting.".to_owned();
            return (
                status,
                [(header::CACHE_CONTROL, "no-store")],
                axum::Json(failure),
            )
                .into_response();
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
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
                StatusCode::TEMPORARY_REDIRECT,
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

/// `response`, read up to `limit` bytes and signed for `proof`; an internal error, signed, in
/// its place past the limit.
async fn sign(
    entry: &ApiState,
    proof: &ControlRequest<'_>,
    response: Response,
    limit: usize,
) -> Response {
    let (mut parts, body) = response.into_parts();
    let (status, mut headers, body) = match read(body, limit).await {
        Ok(body) => (parts.status, std::mem::take(&mut parts.headers), body),
        Err(_) => {
            let (status, failure) = failure(Error::Internal);
            let Ok(body) = serde_json::to_vec(&failure) else {
                return ApiError::from(Error::Internal).into_response();
            };
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            (status, headers, Bytes::from(body))
        }
    };
    if entry
        .auth
        .endpoint
        .control()
        .response_proof(proof, status.as_u16(), &mut headers, &body)
        .is_err()
    {
        return ApiError::from(Error::Internal).into_response();
    }
    parts.status = status;
    parts.headers = headers;
    Response::from_parts(parts, Body::from(body))
}

/// The whole of `body`, at most `limit` bytes. Fails with `PayloadTooLarge` past the limit and
/// with `InvalidRequest` when the body cannot be read.
async fn read(body: Body, limit: usize) -> Result<Bytes, Error> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Error::InvalidRequest)?;
        if chunk.len() > limit - bytes.len() {
            return Err(Error::PayloadTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(bytes))
}

/// Whether the declared `pattern` matches `path`, a `{name}` segment matching any one segment.
fn matches(pattern: &str, path: &str) -> bool {
    let mut patterns = pattern.split('/');
    let mut segments = path.split('/');
    loop {
        match (patterns.next(), segments.next()) {
            (None, None) => return true,
            (Some(expected), Some(segment)) => {
                if !(expected == segment
                    || expected.starts_with('{') && expected.ends_with('}') && !segment.is_empty())
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}
