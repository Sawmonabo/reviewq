use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_core::access::AppError;
use reviewq_core::events::Snapshot;
use reviewq_core::hosts::{DeliveryOutcome, DeliveryReceipt, MessageBody, receipt, send_message};
use reviewq_protocol::api::sessions::{
    DeliveryReceipt as ReceiptDto, DeliveryReceiptResponse, DeliveryReceiptState, ObservedInputDto,
    SendMessageRequest,
};
use reviewq_protocol::ids::{ReceiptId, ResourceId, RunId, SessionKey, TranscriptItemId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;
use sha2::{Digest, Sha256};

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
    if !entry.sends_allowed {
        return Err(AppError::Forbidden.into());
    }
    let input: SendMessageRequest =
        serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidRequest)?;
    let result = send_message(
        entry.store.as_ref(),
        actor,
        parse(&run)?,
        parse(&session)?,
        parse(input.submission_id.as_str())?,
        MessageBody::new(input.text.as_str())?,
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
    let result = receipt(
        entry.store.as_ref(),
        actor,
        parse(&run)?,
        parse(&session)?,
        parse(&submission)?,
    )
    .await?;
    Ok(Json(project(result)?))
}

pub(in crate::entry) fn project(
    stored: Snapshot<DeliveryReceipt>,
) -> Result<DeliveryReceiptResponse, AppError> {
    let row = stored.value;
    let state = match row.outcome {
        DeliveryOutcome::Queued => DeliveryReceiptState::Queued { observed_input: () },
        DeliveryOutcome::Dispatching => DeliveryReceiptState::Dispatching { observed_input: () },
        DeliveryOutcome::Started(input) => DeliveryReceiptState::Started {
            observed_input: ObservedInputDto {
                turn_id: input.turn_id.clone(),
                entry_id: TranscriptItemId::new(input.entry_id.as_str())
                    .map_err(|_| AppError::Internal)?,
            },
        },
        DeliveryOutcome::Rejected => DeliveryReceiptState::Rejected { observed_input: () },
        DeliveryOutcome::Uncertain => DeliveryReceiptState::Uncertain { observed_input: () },
    };
    let report_ref = row
        .report_ref
        .map(|reference| {
            let resource = |id: &ReceiptId| {
                reviewq_protocol::ids::ResourceId::new(id.as_str()).map_err(|_| AppError::Internal)
            };
            Ok::<_, AppError>(reviewq_protocol::api::sessions::DeliveryReportRef {
                receipt_id: resource(&reference.receipt_id)?,
                report_hash: reference.report_hash.clone(),
                current_receipt_id: reference
                    .current_receipt_id
                    .as_ref()
                    .map(resource)
                    .transpose()?,
            })
        })
        .transpose()?;
    Ok(Success {
        cursor: stored.cursor,
        data: ReceiptDto {
            submission_id: row.submission_id.clone(),
            run_id: row.target.run_id().clone(),
            session_key: row.target.session_key().clone(),
            state,
            report_ref,
            created_at: Timestamp::from_unix_milliseconds(row.created_at_ms)
                .ok_or(AppError::Internal)?,
            updated_at: Timestamp::from_unix_milliseconds(row.updated_at_ms)
                .ok_or(AppError::Internal)?,
        },
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MessageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct MessageCursor(i64, i64, ResourceId);

pub(super) async fn list(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    super::error::ApiQuery(query): super::error::ApiQuery<MessageQuery>,
) -> Result<Json<Success<reviewq_protocol::api::sessions::messages::MessageHistoryPage>>, ApiError>
{
    use reviewq_core::hosts::{MAX_MESSAGE_HISTORY_PAGE, MessagePosition};
    use reviewq_protocol::ids::PageCursor;
    use reviewq_protocol::reply::Page;

    let actor = entry.auth.browser_actor(&headers, false)?;
    let limit = query.limit.unwrap_or(MAX_MESSAGE_HISTORY_PAGE);
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let scope = serde_json::to_vec(&("browser-messages-v2", run.as_str(), session.as_str(), limit))
        .map_err(|_| AppError::Internal)?;
    let endpoint = &entry.auth.endpoint;
    let cursor: Option<MessageCursor> = query
        .cursor
        .as_deref()
        .map(|token| endpoint.decode_cursor(&scope, token))
        .transpose()?;
    let after = cursor
        .as_ref()
        .map(|MessageCursor(time, row_id, _)| MessagePosition {
            created_at_ms: *time,
            row_id: *row_id,
        });
    let stored = entry
        .store
        .read_messages(actor, run.clone(), session.clone(), after, limit)
        .await?;
    if let Some(MessageCursor(_, _, expected)) = cursor {
        let found = stored
            .value
            .cursor_message_id
            .as_ref()
            .ok_or(AppError::CursorExpired)?;
        if display_message_id(&run, &session, found.as_str())? != expected {
            return Err(AppError::CursorExpired.into());
        }
    }
    let mut budget: usize = 512 * 1024 - 4096;
    let mut last = None;
    let mut has_more = stored.value.has_more;
    let mut items = Vec::new();
    for message in stored.value.items {
        let time = message.position.created_at_ms;
        let row_id = message.position.row_id;
        let item = project_message(&run, &session, message)?;
        let charge = serde_json::to_vec(&item)
            .map_err(|_| AppError::Internal)?
            .len()
            + 1;
        let Some(remaining) = budget.checked_sub(charge) else {
            has_more = true;
            break;
        };
        budget = remaining;
        last = Some(MessageCursor(time, row_id, item.message_id.clone()));
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| {
            let last = last.ok_or(AppError::PayloadTooLarge)?;
            PageCursor::new(&endpoint.encode_cursor(&scope, &last)?).map_err(|_| AppError::Internal)
        })
        .transpose()?;
    let page = Page::new(items, next_cursor).ok_or(AppError::Internal)?;
    Ok(Json(super::pages::success(page, stored.cursor)?))
}

fn project_message(
    run: &RunId,
    session: &SessionKey,
    value: reviewq_core::hosts::RecordedMessage,
) -> Result<reviewq_protocol::api::sessions::messages::MessageHistoryItem, AppError> {
    use reviewq_core::hosts::RecordedPurpose as Purpose;
    use reviewq_protocol::api::sessions::RecordedPurpose;
    use reviewq_protocol::api::sessions::messages::{MessageAttachment, MessageHistoryItem};

    use super::pages::count;

    let resource =
        |value: ReceiptId| ResourceId::new(value.as_str()).map_err(|_| AppError::Internal);
    let attachment = value
        .attachment
        .map(|value| -> Result<_, AppError> {
            Ok(MessageAttachment {
                receipt_id: value.receipt_id.map(resource).transpose()?,
                report_hash: value.report_hash,
                current_receipt_id: value.current_receipt_id.map(resource).transpose()?,
                quote: value.quote,
                quote_offset: value.quote_offset.map(count).transpose()?,
            })
        })
        .transpose()?;
    Ok(MessageHistoryItem {
        message_id: display_message_id(run, session, value.message_id.as_str())?,
        submission_id: value.submission_id.clone(),
        purpose: match value.purpose {
            Purpose::User => RecordedPurpose::User,
            Purpose::ReportFeedback => RecordedPurpose::ReportFeedback,
            Purpose::CodexRecovery => RecordedPurpose::CodexRecovery,
            Purpose::ThreadFollowup => RecordedPurpose::ThreadFollowup,
            Purpose::Publication => RecordedPurpose::Publication,
        },
        state: recorded_state(value.state),
        outcome_detail: value.outcome_detail,
        followup_batch_id: value
            .followup_batch_id
            .map(|id| ResourceId::new(&id).map_err(|_| AppError::Internal))
            .transpose()?,
        text: value.text,
        attachment,
        native_turn_id: value.native_turn_id,
        native_entry_id: value
            .native_entry_id
            .map(|id| TranscriptItemId::new(id.as_str()).map_err(|_| AppError::Internal))
            .transpose()?,
        service_admitted: value.service_admitted,
        created_at: Timestamp::from_unix_milliseconds(value.position.created_at_ms)
            .ok_or(AppError::Internal)?,
        updated_at: Timestamp::from_unix_milliseconds(value.updated_at_ms)
            .ok_or(AppError::Internal)?,
    })
}

pub(super) fn display_message_id(
    run: &RunId,
    session: &SessionKey,
    native_correlation: &str,
) -> Result<ResourceId, AppError> {
    let mut hash = Sha256::new();
    hash.update(b"reviewq-message-display-v1");
    for value in [run.as_str(), session.as_str(), native_correlation] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    ResourceId::new(&URL_SAFE_NO_PAD.encode(hash.finalize())).map_err(|_| AppError::Internal)
}

pub(in crate::entry) fn recorded_state(
    value: reviewq_core::hosts::DeliveryState,
) -> reviewq_protocol::api::sessions::DeliveryState {
    use reviewq_core::hosts::DeliveryState as State;
    use reviewq_protocol::api::sessions::DeliveryState;
    match value {
        State::Queued => DeliveryState::Queued,
        State::Dispatching => DeliveryState::Dispatching,
        State::Started => DeliveryState::Started,
        State::Rejected => DeliveryState::Rejected,
        State::Uncertain => DeliveryState::Uncertain,
    }
}
