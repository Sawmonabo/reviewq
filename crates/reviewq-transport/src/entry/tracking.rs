use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_core::queue::{TicketQuery, TicketReply};
use reviewq_protocol::api::queue as dto;
use reviewq_protocol::ids::TicketKey;

use super::error::{ApiBytes, ApiPath as Path, ApiQuery as Query};
use super::pages::parse;
use super::{ApiError, Entry};

pub(super) async fn track(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(body): ApiBytes,
) -> Result<Json<dto::tracking::TrackReviewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let request: dto::tracking::TrackReviewRequest =
        serde_json::from_slice(&body).map_err(|_| Error::InvalidRequest)?;
    Ok(Json(
        entry
            .core
            .queue()
            .track(&entry.source, actor, request)
            .await?,
    ))
}

pub(super) async fn ticket(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(raw_key): Path<String>,
    Query(query): Query<TicketQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let key: TicketKey = parse(&raw_key.to_ascii_uppercase())?;
    let reply = entry
        .core
        .queue()
        .ticket(&entry.source, actor, key, query)
        .await?;
    Ok(match reply {
        TicketReply::Detail(body) => Json(body).into_response(),
        TicketReply::Comments(body) => Json(body).into_response(),
    })
}
