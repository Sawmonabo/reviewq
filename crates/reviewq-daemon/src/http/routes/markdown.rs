//! Texts the browser holds past the reader's limits, cut into windows by the service.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use reviewq_protocol::api::markdown::MarkdownCutsResponse;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiBytes, BrowserRead};
use crate::http::reply::success;

/// The largest text the browser posts: every text it holds whole is bounded under it upstream.
/// The body is read through axum's limited body, so a larger one ends the read.
pub(crate) const MAX_CUT_BYTES: usize = 8 * 1024 * 1024;

/// The windows of a posted text, without the text, which the browser slices from its own copy.
pub(crate) async fn cut(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(_): BrowserRead,
    ApiBytes(body): ApiBytes,
) -> Result<Json<MarkdownCutsResponse>, ApiError> {
    let cuts = reviewq_core::markdown::cut_posted(body.to_vec()).await?;
    Ok(Json(success(cuts, entry.committed()?)?))
}
