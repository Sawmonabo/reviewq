use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use reviewq_core::Error;
use reviewq_core::sessions::MessageBody;
use reviewq_core::sessions::messages::project;
use reviewq_protocol::api::sessions::messages::MessageHistoryPage;
use reviewq_protocol::api::sessions::{DeliveryReceiptResponse, SendMessageRequest};
use reviewq_protocol::reply::Success;

use super::error::{ApiBytes, ApiPath as Path};
use super::pages::parse;
use super::{ApiError, Entry};

pub(super) async fn send(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<(StatusCode, Json<DeliveryReceiptResponse>), ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    if !entry.core.sends_allowed() {
        return Err(Error::Forbidden.into());
    }
    let input: SendMessageRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let result = entry
        .core
        .sessions()
        .send_to_lead(
            actor,
            parse(&run)?,
            Some(parse(&session)?),
            parse(input.submission_id.as_str())?,
            MessageBody::new(input.text.as_str())?,
            None,
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(project(result)?)))
}

pub(super) async fn get(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session, submission)): Path<(String, String, String)>,
) -> Result<Json<DeliveryReceiptResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let result = entry
        .core
        .sessions()
        .receipt(actor, parse(&run)?, parse(&session)?, parse(&submission)?)
        .await?;
    Ok(Json(project(result)?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MessageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

pub(super) async fn list(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    super::error::ApiQuery(query): super::error::ApiQuery<MessageQuery>,
) -> Result<Json<Success<MessageHistoryPage>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let page = entry
        .core
        .sessions()
        .messages(
            actor,
            parse(&run)?,
            parse(&session)?,
            query.limit,
            query.cursor.as_deref(),
        )
        .await?;
    Ok(Json(page))
}
