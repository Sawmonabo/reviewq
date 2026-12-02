use std::sync::Arc;

use axum::Json;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_protocol::api::queue as dto;
use reviewq_protocol::reply::Success;

use super::error::ApiPath as Path;
use super::pages::parse;
use super::{ApiError, Entry, control_ops};

pub(super) async fn sync(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
) -> Result<Json<Success<dto::QueueSync>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let state = entry.core.queue().sync(&entry.source, actor).await?;
    Ok(Json(Success {
        data: state.value,
        cursor: state.cursor,
    }))
}

pub(super) async fn start(
    State(entry): State<Arc<Entry>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    respond(
        &entry,
        &uri,
        &headers,
        "POST",
        StatusCode::ACCEPTED,
        entry.core.queue().refresh(&entry.source),
    )
    .await
}

pub(super) async fn status(
    State(entry): State<Arc<Entry>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    respond(&entry, &uri, &headers, "GET", StatusCode::OK, async {
        entry.core.queue().refresh_receipt(parse(&id)?).await
    })
    .await
}

async fn respond(
    entry: &Entry,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    method: &'static str,
    status: StatusCode,
    value: impl std::future::Future<Output = Result<dto::RefreshResponse, Error>>,
) -> Result<Response, ApiError> {
    if headers.contains_key("x-reviewq-control") {
        let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
        let proof = entry.auth.control(method, target, headers, b"")?;
        return control_ops::signed(entry, &proof, status, value.await);
    }
    entry.auth.browser_actor(headers, method == "POST")?;
    Ok((status, Json(value.await?)).into_response())
}
