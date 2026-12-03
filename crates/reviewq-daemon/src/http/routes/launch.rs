//! The dashboard's launch routes: the catalogue, the preview, the start, the receipt and the
//! cancel of a launch still in line.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;

use reviewq_core::launch::ReceiptReply;
use reviewq_protocol::api::launch as dto;
use reviewq_protocol::ids::{ReviewId, SubmissionId};

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiBytes, ApiJson, ApiPath as Path, BrowserRead, BrowserWrite};
use crate::http::reply::{parse, success};

pub(crate) async fn catalog(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::RunCatalogRequest>,
) -> Result<Json<dto::RunCatalogResponse>, ApiError> {
    let found = entry.core.launch().catalog(actor, request).await?;
    Ok(Json(success(found.value, found.cursor)?))
}

pub(crate) async fn prepare(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(request): ApiJson<dto::PrepareRequest>,
) -> Result<Json<dto::PreviewResponse>, ApiError> {
    let prepared = entry.core.launch().prepare(actor, request).await?;
    Ok(Json(success(prepared.value, prepared.cursor)?))
}

pub(crate) async fn start(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    let reply = entry.core.launch().start(actor, &bytes).await?;
    answer(&entry, reply)
}

pub(crate) async fn receipt(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((review, submission)): Path<(String, String)>,
) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    let (review, submission): (ReviewId, SubmissionId) = (parse(&review)?, parse(&submission)?);
    let reply = entry
        .core
        .launch()
        .receipt(actor, review, submission)
        .await?;
    answer(&entry, reply)
}

/// Cancelling a dashboard launch that still waits in line, before anything of it reached the
/// host.
///
/// Withdraws the launch `submission` of `review` while it waits for a slot, or waits out a
/// passing failure: it leaves the line and the saved line, and a later start of the same
/// submission is refused. One that holds a slot, was claimed or ended is `conflict`, which its
/// receipt explains; one never seen is `not_found`.
pub(crate) async fn cancel(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path((review, submission)): Path<(String, String)>,
) -> Result<Json<dto::CancelResponse>, ApiError> {
    let (review, submission): (ReviewId, SubmissionId) = (parse(&review)?, parse(&submission)?);
    entry
        .core
        .launch()
        .cancel(actor, review.clone(), submission.clone())
        .await?;
    let cancelled = dto::Cancelled {
        review_id: review.clone(),
        submission_id: submission.clone(),
    };
    Ok(Json(success(cancelled, entry.committed()?)?))
}

/// A receipt with the cursor it was read at, or, for a launch in line, the journal's.
fn answer(entry: &ApiState, reply: ReceiptReply) -> Result<Json<dto::ReceiptResponse>, ApiError> {
    Ok(Json(match reply {
        ReceiptReply::Saved(saved) => success(saved.value, saved.cursor)?,
        ReceiptReply::Unsaved(receipt) => success(receipt, entry.committed()?)?,
    }))
}
