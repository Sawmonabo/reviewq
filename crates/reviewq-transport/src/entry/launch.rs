//! The dashboard's launch routes: the catalogue, the preview, the start, the receipt and the
//! cancel of a launch still in line.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::launch::ReceiptReply;
use reviewq_protocol::api::launch as dto;
use reviewq_protocol::ids::{ReviewId, SubmissionId};
use serde::de::DeserializeOwned;

use super::error::{ApiBytes, ApiPath as Path};
use super::pages::{parse, success};
use super::{ApiError, Entry};

pub(super) use cancel::cancel;

mod cancel;

pub(super) async fn catalog(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::RunCatalogResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::RunCatalogRequest = decode(&bytes)?;
    let found = entry
        .core
        .launch()
        .catalog(&entry.launch, actor, request)
        .await?;
    Ok(Json(success(found.value, found.cursor)?))
}

pub(super) async fn prepare(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::PreviewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::PrepareRequest = decode(&bytes)?;
    let prepared = entry
        .core
        .launch()
        .prepare(&entry.launch, actor, request)
        .await?;
    Ok(Json(success(prepared.value, prepared.cursor)?))
}

pub(super) async fn start(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let reply = entry
        .core
        .launch()
        .start(&entry.launch, actor, &bytes)
        .await?;
    answer(&entry, reply)
}

pub(super) async fn receipt(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((review, submission)): Path<(String, String)>,
) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let (review, submission): (ReviewId, SubmissionId) = (parse(&review)?, parse(&submission)?);
    let reply = entry
        .core
        .launch()
        .receipt(&entry.launch, actor, review, submission)
        .await?;
    answer(&entry, reply)
}

/// A receipt with the cursor it was read at, or, for a launch in line, the journal's.
fn answer(entry: &Entry, reply: ReceiptReply) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    Ok(Json(match reply {
        ReceiptReply::Saved(saved) => success(saved.value, saved.cursor)?,
        ReceiptReply::Unsaved(receipt) => success(receipt, entry.committed()?)?,
    }))
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}
