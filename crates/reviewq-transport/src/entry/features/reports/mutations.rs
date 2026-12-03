use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use reviewq_core::Error;
use reviewq_core::sessions::{MessageBody, ReportQuote, ReportRef};
use reviewq_protocol::api::reports as dto;
use reviewq_protocol::api::sessions::DeliveryReceiptResponse;
use reviewq_protocol::ids::{ReportHash, ResourceId};
use reviewq_protocol::reply::Success;

use crate::entry::error::{ApiBytes, ApiPath as Path};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(in crate::entry::features) async fn set_disposition(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::DispositionReceipt>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: dto::DispositionRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let stored = entry
        .core
        .reports()
        .set_disposition(actor, parse(&run)?, input)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(in crate::entry::features) async fn viewed(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::ViewedReceipt>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: dto::ViewedRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let stored = entry
        .core
        .reports()
        .mark_viewed(actor, parse(&run)?, input)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(in crate::entry::features) async fn feedback(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<(StatusCode, Json<DeliveryReceiptResponse>), ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    if !entry.sends_allowed {
        return Err(Error::Forbidden.into());
    }
    let run = parse(&run)?;
    let input: dto::FeedbackRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let reference = feedback_reference(
        input.receipt_id,
        input.report_hash,
        &input.quote,
        input.quote_ref,
    )?;
    let receipt = entry
        .core
        .sessions()
        .send_to_lead(
            actor,
            run,
            None,
            parse(input.submission_id.as_str())?,
            MessageBody::new(input.text.as_str())?,
            Some(reference),
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(reviewq_core::sessions::messages::project(receipt)?),
    ))
}

pub(in crate::entry) fn feedback_reference(
    receipt_id: ResourceId,
    report_hash: ReportHash,
    text: &str,
    range: Option<dto::QuoteRef>,
) -> Result<ReportRef, Error> {
    let quote = match range {
        Some(range) => {
            let quote = ReportQuote::new(MessageBody::new(text)?, range.offset.get())?;
            if quote.length() != range.length.get() {
                return Err(Error::InvalidRequest);
            }
            Some(quote)
        }
        None if text.is_empty() => None,
        None => return Err(Error::InvalidRequest),
    };
    Ok(ReportRef {
        receipt_id: parse(receipt_id.as_str())?,
        report_hash: parse(report_hash.as_str())?,
        quote,
    })
}
