//! The changes routes: each reads its request, asks core's changes pages and writes the reply.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_core::changes::{
    ApprovalQuery, ChangeQuery, DestinationQuery, DiscussionQuery, NoteSearchQuery, PathQuery,
    SearchQuery, SourceQuery,
};
use reviewq_protocol::api::changes::notes::{
    DiscussionDestinationResponse, DiscussionSearchResponse,
};
use reviewq_protocol::api::changes::{self as dto, PatchSearchResponse};
use reviewq_protocol::ids::PatchETag;

use super::error::{ApiPath as Path, ApiQuery as Query};
use super::{ApiError, Entry};

pub(super) use raw::patch;

mod raw;

pub(super) async fn revision(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
) -> Result<Json<dto::CurrentPatchRevisionResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .revision(&entry.source, actor, &review)
            .await?,
    ))
}

pub(super) async fn files(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<ChangeQuery>,
) -> Result<Json<dto::PatchFileIndexResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .files(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn selected(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<ChangeQuery>,
) -> Result<Json<dto::SelectedPatchResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .selected(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn paths(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<dto::PatchPathsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .paths(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn source(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<SourceQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let mut matches = headers.get_all(header::IF_MATCH).iter();
    let if_match = matches
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|_| matches.next().is_none())
        .and_then(|value| PatchETag::new(value).ok());
    let (bytes, etag) = entry
        .core
        .changes()
        .patch_source(&entry.source, actor, &review, query, if_match)
        .await?;
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(|_| Error::Internal)?,
    );
    Ok(response)
}

pub(super) async fn search(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<PatchSearchResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .search(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn discussions(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<DiscussionQuery>,
) -> Result<Json<dto::PatchDiscussionsResponse>, ApiError> {
    query.check()?;
    let actor = entry.auth.browser_actor(&headers, false)?;
    let with_text = headers
        .get("x-reviewq-discussion-text")
        .is_some_and(|value| value.as_bytes() == b"1");
    Ok(Json(
        entry
            .core
            .changes()
            .discussions(&entry.source, actor, &review, query, with_text)
            .await?,
    ))
}

pub(super) async fn search_notes(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<NoteSearchQuery>,
) -> Result<Json<DiscussionSearchResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .search_notes(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn note_destination(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<DestinationQuery>,
) -> Result<Json<DiscussionDestinationResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .note_destination(&entry.source, actor, &review, query)
            .await?,
    ))
}

pub(super) async fn approvals(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<ApprovalQuery>,
) -> Result<Json<dto::approvals::ApprovalViewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .changes()
            .approvals(&entry.source, actor, &review, query)
            .await?,
    ))
}
