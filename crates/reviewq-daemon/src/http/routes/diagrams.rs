//! `GET /drawings/{reference}`: an official drawing, read from disk once its reference and
//! its owner check out.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::header;
use axum::response::Response;
use reviewq_core::Error;
use reviewq_core::markdown::DRAWING_RECIPE;

use crate::diagrams::{Locator, TOKEN, authorized};
use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiPath as Path, BrowserRead};
use crate::http::reply::parse;

pub(crate) async fn read(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(reference): Path<String>,
) -> Result<Response, ApiError> {
    let locator: Locator = entry.core.decode_cursor(TOKEN, &reference)?;
    if locator.recipe != DRAWING_RECIPE {
        return Err(Error::CursorExpired.into());
    }
    authorized(&entry, actor, &locator.owner, locator.source_hash.as_str()).await?;
    let renderer = entry.drawings.renderer.as_ref().ok_or(Error::NotFound)?;
    let svg = renderer
        .read(parse(locator.source_hash.as_str())?, parse(&locator.font)?)
        .await?;
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "image/svg+xml")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'; style-src 'unsafe-inline'",
        )
        .body(Body::from(svg))
        .map_err(|_| Error::Internal)?)
}
