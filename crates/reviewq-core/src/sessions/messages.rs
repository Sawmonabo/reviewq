//! Messages to a lead: what one message holds, its purpose, the report it quotes, and the
//! private history of a session's messages.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_protocol::api::reports::QuoteRef;
use reviewq_protocol::api::sessions::messages::{
    MessageAttachment as WireAttachment, MessageHistoryItem, MessageHistoryPage,
};
use reviewq_protocol::api::sessions::{
    DeliveryReceipt as ReceiptDto, DeliveryReceiptResponse, DeliveryReceiptState,
    DeliveryReportRef, DeliveryState as WireDeliveryState, ObservedInputDto,
    RecordedPurpose as WirePurpose,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{
    InputId, MessageId, PageCursor, ReceiptId, ReportHash, ResourceId, ReviewId, RunId, SessionKey,
    SubmissionId, TranscriptItemId, TurnId,
};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::rows::{parse, text};
use crate::sessions::identity::LeadTarget;
use crate::sessions::{DeliveryOutcome, DeliveryReceipt, DeliveryState, Sessions, authorize_run};

const MAX_MESSAGE_CHARACTERS: usize = 12_000;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub const MAX_MESSAGE_HISTORY_PAGE: u16 = 20;

/// A user message admitted to the native outbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmitMessage {
    pub target: LeadTarget,
    pub submission_id: SubmissionId,
    pub text: MessageBody,
    pub purpose: MessagePurpose,
    pub report_ref: Option<ReportRef>,
}

/// A retry may omit the session when its first submission selected a sole lead.
pub struct MessageReplay {
    pub review: ReviewId,
    pub session: Option<SessionKey>,
    pub submission: SubmissionId,
    pub text: MessageBody,
    pub report: Option<ReportRef>,
}

impl SubmitMessage {
    pub fn user_input(
        target: LeadTarget,
        submission_id: SubmissionId,
        text: MessageBody,
        report_ref: Option<ReportRef>,
    ) -> Self {
        Self {
            target,
            submission_id,
            text,
            purpose: if report_ref.is_some() {
                MessagePurpose::ReportFeedback
            } else {
                MessagePurpose::User
            },
            report_ref,
        }
    }
}

/// The original, bounded user message. Whitespace is preserved byte-for-byte.
#[derive(Clone, Eq, PartialEq)]
pub struct MessageBody(Box<str>);

impl MessageBody {
    pub fn new(value: &str) -> Result<Self, Error> {
        if value.is_empty()
            || value.chars().take(MAX_MESSAGE_CHARACTERS + 1).count() > MAX_MESSAGE_CHARACTERS
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Self(value.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for MessageBody {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("MessageBody(<private>)")
    }
}

/// The purpose of a durable lead message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessagePurpose {
    User,
    ReportFeedback,
    Publication,
    ThreadFollowup,
    Recovery,
}

impl MessagePurpose {
    pub fn requires_new_turn(self) -> bool {
        matches!(
            self,
            Self::Publication | Self::ThreadFollowup | Self::Recovery
        )
    }
}

/// The displayed immutable report referenced by a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportRef {
    pub receipt_id: ReceiptId,
    pub report_hash: ReportHash,
    pub quote: Option<ReportQuote>,
}

/// Exact nonempty source text at a Unicode scalar range in the displayed report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportQuote {
    text: MessageBody,
    offset: u64,
}

impl ReportQuote {
    /// Bounds the addressed range without changing the supplied source bytes.
    pub fn new(text: MessageBody, offset: u64) -> Result<Self, Error> {
        let length = text.as_str().chars().count() as u64;
        if offset > MAX_SAFE_INTEGER - length {
            return Err(Error::InvalidRequest);
        }
        Ok(Self { text, offset })
    }

    pub fn text(&self) -> &MessageBody {
        &self.text
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn length(&self) -> u64 {
        self.text.as_str().chars().count() as u64
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessagePosition {
    pub created_at_ms: i64,
    pub row_id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordedPurpose {
    User,
    ReportFeedback,
    Recovery,
    ThreadFollowup,
    Publication,
}

pub struct MessageAttachment {
    pub receipt_id: Option<ReceiptId>,
    pub report_hash: Option<ReportHash>,
    pub current_receipt_id: Option<ReceiptId>,
    pub quote: Option<String>,
    pub quote_offset: Option<u64>,
}

pub struct RecordedMessage {
    pub position: MessagePosition,
    pub message_id: MessageId,
    pub submission_id: SubmissionId,
    pub purpose: RecordedPurpose,
    pub state: DeliveryState,
    pub outcome_detail: Option<String>,
    pub followup_batch_id: Option<String>,
    pub text: String,
    pub attachment: Option<MessageAttachment>,
    pub native_turn_id: Option<TurnId>,
    pub native_entry_id: Option<InputId>,
    pub service_admitted: bool,
    pub updated_at_ms: i64,
}

pub struct MessageHistory {
    pub items: Vec<RecordedMessage>,
    pub has_more: bool,
    pub cursor_message_id: Option<MessageId>,
}

/// The history page's cursor: the last item's time, row and shown ID.
#[derive(serde::Deserialize, serde::Serialize)]
struct MessageCursor(i64, i64, ResourceId);

impl Sessions<'_> {
    /// One page of a session's private message history, newest first, at most
    /// `limit` messages (20 when none is given) and at most 508 KiB of items.
    pub async fn messages(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        limit: Option<u16>,
        cursor: Option<&str>,
    ) -> Result<Success<MessageHistoryPage>, Error> {
        let limit = limit.unwrap_or(MAX_MESSAGE_HISTORY_PAGE);
        let scope =
            serde_json::to_vec(&("browser-messages-v2", run.as_str(), session.as_str(), limit))
                .map_err(|_| Error::Internal)?;
        let core = self.core;
        let cursor: Option<MessageCursor> = cursor
            .map(|token| core.decode_cursor(&scope, token))
            .transpose()?;
        let after = cursor
            .as_ref()
            .map(|MessageCursor(time, row_id, _)| MessagePosition {
                created_at_ms: *time,
                row_id: *row_id,
            });
        let stored = self
            .read_messages(actor, run.clone(), session.clone(), after, limit)
            .await?;
        if let Some(MessageCursor(_, _, expected)) = cursor {
            let found = stored
                .value
                .cursor_message_id
                .as_ref()
                .ok_or(Error::CursorExpired)?;
            if display_message_id(&run, &session, found.as_str())? != expected {
                return Err(Error::CursorExpired);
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
                .map_err(|_| Error::Internal)?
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
                let last = last.ok_or(Error::PayloadTooLarge)?;
                PageCursor::new(&core.encode_cursor(&scope, &last)?).map_err(|_| Error::Internal)
            })
            .transpose()?;
        let page = Page::new(items, next_cursor).ok_or(Error::Internal)?;
        Ok(Success {
            data: page,
            cursor: stored.cursor,
        })
    }

    /// Reads the one canonical private message history. Admission and recovery write it.
    pub async fn read_messages(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        after: Option<MessagePosition>,
        limit: u16,
    ) -> Result<Snapshot<MessageHistory>, Error> {
        if !(1..=MAX_MESSAGE_HISTORY_PAGE).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE run_id=?1 AND session_key=?2)",
                    params![run.as_str(), session.as_str()],
                    |row| row.get(0),
                )?;
                if !exists {
                    return Err(Error::NotFound);
                }
                snapshot(tx, read_page(tx, &run, &session, after, limit)?)
            })
            .await
    }
}

/// A message's receipt as the routes and the agent tools reply with it.
pub fn project(stored: Snapshot<DeliveryReceipt>) -> Result<DeliveryReceiptResponse, Error> {
    let row = stored.value;
    let state = match row.outcome {
        DeliveryOutcome::Queued => DeliveryReceiptState::Queued { observed_input: () },
        DeliveryOutcome::Dispatching => DeliveryReceiptState::Dispatching { observed_input: () },
        DeliveryOutcome::Started(input) => DeliveryReceiptState::Started {
            observed_input: ObservedInputDto {
                turn_id: input.turn_id.clone(),
                entry_id: TranscriptItemId::new(input.entry_id.as_str())
                    .map_err(|_| Error::Internal)?,
            },
        },
        DeliveryOutcome::Rejected => DeliveryReceiptState::Rejected { observed_input: () },
        DeliveryOutcome::Uncertain => DeliveryReceiptState::Uncertain { observed_input: () },
    };
    let report_ref = row
        .report_ref
        .map(|reference| {
            let resource =
                |id: &ReceiptId| ResourceId::new(id.as_str()).map_err(|_| Error::Internal);
            Ok::<_, Error>(DeliveryReportRef {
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
                .ok_or(Error::Internal)?,
            updated_at: Timestamp::from_unix_milliseconds(row.updated_at_ms)
                .ok_or(Error::Internal)?,
        },
    })
}

/// A message's delivery state as the wire names it.
pub fn recorded_state(value: DeliveryState) -> WireDeliveryState {
    match value {
        DeliveryState::Queued => WireDeliveryState::Queued,
        DeliveryState::Dispatching => WireDeliveryState::Dispatching,
        DeliveryState::Started => WireDeliveryState::Started,
        DeliveryState::Rejected => WireDeliveryState::Rejected,
        DeliveryState::Uncertain => WireDeliveryState::Uncertain,
    }
}

/// The ID the browser and the transcript show for a message, made from its correlation with
/// the agent, so the stored ID never leaves the service.
pub fn display_message_id(
    run: &RunId,
    session: &SessionKey,
    native_correlation: &str,
) -> Result<ResourceId, Error> {
    let mut hash = Sha256::new();
    hash.update(b"reviewq-message-display-v1");
    for value in [run.as_str(), session.as_str(), native_correlation] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    ResourceId::new(&URL_SAFE_NO_PAD.encode(hash.finalize())).map_err(|_| Error::Internal)
}

/// The report a feedback message quotes: the displayed version `receipt_id` with hash
/// `report_hash`, and `text` at `range` when the feedback quotes part of it. The report
/// feedback route and `send_agent_message` both check it here. A range whose length is not
/// the text's, text with no range, or an ID that does not parse is `InvalidRequest`.
pub fn feedback_reference(
    receipt_id: ResourceId,
    report_hash: ReportHash,
    text: &str,
    range: Option<QuoteRef>,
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
        receipt_id: receipt_id
            .as_str()
            .parse()
            .map_err(|_| Error::InvalidRequest)?,
        report_hash: report_hash
            .as_str()
            .parse()
            .map_err(|_| Error::InvalidRequest)?,
        quote,
    })
}

fn read_page(
    db: &Connection,
    run: &RunId,
    session: &SessionKey,
    after: Option<MessagePosition>,
    limit: u16,
) -> Result<MessageHistory, Error> {
    let cursor_message_id: Option<MessageId> = after
        .as_ref()
        .map(|position| {
            let id: String = db
                .prepare_cached(
                    "SELECT message_id FROM messages
                     WHERE rowid=?1 AND run_id=?2 AND session_key=?3 AND created_at_ms=?4",
                )?
                .query_row(
                    params![
                        position.row_id,
                        run.as_str(),
                        session.as_str(),
                        position.created_at_ms
                    ],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(Error::CursorExpired)?;
            parse(&id)
        })
        .transpose()?;
    let (time, id) = after
        .as_ref()
        .zip(cursor_message_id.as_ref())
        .map_or((None, ""), |(p, id)| (Some(p.created_at_ms), id.as_str()));
    let mut statement = db.prepare_cached(
        "SELECT message_id, submission_id, purpose, state, body, receipt_id, report_hash,
            current_receipt_id, quoted_text, quoted_offset, agent_turn_id, agent_input_id,
            actor_key IS NOT NULL, created_at_ms, updated_at_ms, outcome_detail, followup_batch_id,
            rowid
         FROM messages
         WHERE run_id=?1 AND session_key=?2 AND (?3 IS NULL OR (created_at_ms, message_id)<(?3,?4))
         ORDER BY created_at_ms DESC, message_id DESC LIMIT ?5",
    )?;
    let mut rows = statement.query(params![run.as_str(), session.as_str(), time, id, limit + 1])?;
    let mut items = Vec::with_capacity(usize::from(limit));
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            return Ok(MessageHistory {
                items,
                has_more: true,
                cursor_message_id,
            });
        }
        items.push(decode(row)?);
    }
    Ok(MessageHistory {
        items,
        has_more: false,
        cursor_message_id,
    })
}

fn decode(row: &Row<'_>) -> Result<RecordedMessage, Error> {
    let attachment = MessageAttachment {
        receipt_id: optional(row, 5)?,
        report_hash: optional(row, 6)?,
        current_receipt_id: optional(row, 7)?,
        quote: row.get(8)?,
        quote_offset: row
            .get::<_, Option<i64>>(9)?
            .map(u64::try_from)
            .transpose()
            .map_err(|_| Error::Internal)?,
    };
    let has_attachment = attachment.receipt_id.is_some()
        || attachment.report_hash.is_some()
        || attachment.current_receipt_id.is_some()
        || attachment.quote.is_some();
    let purpose = match text(row, 2)? {
        "user" => RecordedPurpose::User,
        "report_feedback" => RecordedPurpose::ReportFeedback,
        "recovery" => RecordedPurpose::Recovery,
        "thread_followup" => RecordedPurpose::ThreadFollowup,
        "publication" => RecordedPurpose::Publication,
        _ => return Err(Error::Internal),
    };
    let state = match text(row, 3)? {
        "queued" => DeliveryState::Queued,
        "dispatching" => DeliveryState::Dispatching,
        "started" => DeliveryState::Started,
        "rejected" => DeliveryState::Rejected,
        "uncertain" => DeliveryState::Uncertain,
        _ => return Err(Error::Internal),
    };
    Ok(RecordedMessage {
        position: MessagePosition {
            created_at_ms: row.get(13)?,
            row_id: row.get(17)?,
        },
        message_id: parse(text(row, 0)?)?,
        submission_id: parse(text(row, 1)?)?,
        purpose,
        state,
        text: row.get(4)?,
        attachment: has_attachment.then_some(attachment),
        native_turn_id: optional(row, 10)?,
        native_entry_id: optional(row, 11)?,
        service_admitted: row.get(12)?,
        outcome_detail: row
            .get::<_, Option<String>>(15)?
            .filter(|detail| detail != super::delivery::AWAITING_INPUT),
        followup_batch_id: row.get(16)?,
        updated_at_ms: row.get(14)?,
    })
}

fn project_message(
    run: &RunId,
    session: &SessionKey,
    value: RecordedMessage,
) -> Result<MessageHistoryItem, Error> {
    let resource = |value: ReceiptId| ResourceId::new(value.as_str()).map_err(|_| Error::Internal);
    let attachment = value
        .attachment
        .map(|value| -> Result<_, Error> {
            Ok(WireAttachment {
                receipt_id: value.receipt_id.map(resource).transpose()?,
                report_hash: value.report_hash,
                current_receipt_id: value.current_receipt_id.map(resource).transpose()?,
                quote: value.quote,
                quote_offset: value
                    .quote_offset
                    .map(|offset| SafeCount::new(offset).ok_or(Error::Internal))
                    .transpose()?,
            })
        })
        .transpose()?;
    Ok(MessageHistoryItem {
        message_id: display_message_id(run, session, value.message_id.as_str())?,
        submission_id: value.submission_id.clone(),
        purpose: match value.purpose {
            RecordedPurpose::User => WirePurpose::User,
            RecordedPurpose::ReportFeedback => WirePurpose::ReportFeedback,
            RecordedPurpose::Recovery => WirePurpose::Recovery,
            RecordedPurpose::ThreadFollowup => WirePurpose::ThreadFollowup,
            RecordedPurpose::Publication => WirePurpose::Publication,
        },
        state: recorded_state(value.state),
        outcome_detail: value.outcome_detail,
        followup_batch_id: value
            .followup_batch_id
            .map(|id| ResourceId::new(&id).map_err(|_| Error::Internal))
            .transpose()?,
        text: value.text,
        attachment,
        agent_turn_id: value.native_turn_id,
        transcript_item_id: value
            .native_entry_id
            .map(|id| TranscriptItemId::new(id.as_str()).map_err(|_| Error::Internal))
            .transpose()?,
        service_admitted: value.service_admitted,
        created_at: Timestamp::from_unix_milliseconds(value.position.created_at_ms)
            .ok_or(Error::Internal)?,
        updated_at: Timestamp::from_unix_milliseconds(value.updated_at_ms)
            .ok_or(Error::Internal)?,
    })
}

fn optional<T: std::str::FromStr>(row: &Row<'_>, index: usize) -> Result<Option<T>, Error> {
    let value: Option<String> = row.get(index)?;
    value.as_deref().map(parse).transpose()
}
