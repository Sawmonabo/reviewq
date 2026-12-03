//! Resolve a private pasted passage against an exact authorized report version.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::reports::ReportReference;
use reviewq_core::sessions::MessageBody;
use reviewq_protocol::api::reports::{QuoteResolveRequest, ResolvedQuote};
use reviewq_protocol::reply::Success;

use crate::entry::error::{ApiBytes, ApiPath as Path};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(in crate::entry) async fn resolve(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<ResolvedQuote>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: QuoteResolveRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let reference = ReportReference {
        receipt_id: parse(&receipt)?,
        hash: parse(input.sha256.as_str())?,
    };
    let stored = entry
        .core
        .reports()
        .resolve_quote(
            actor,
            parse(&run)?,
            reference,
            MessageBody::new(input.text.as_str())?,
        )
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
