//! Messages to a lead: what one message holds, its purpose, the report it quotes, and the
//! private history of a session's messages.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{
    InputId, MessageId, ReceiptId, ReportHash, ResourceId, ReviewId, RunId, SessionKey,
    SubmissionId, TurnId,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::reports::authorize_run;
use crate::rows::{parse, text};
use crate::sessions::DeliveryState;
use crate::sessions::identity::LeadTarget;
use crate::{Core, Error};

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
    CodexRecovery,
}

impl MessagePurpose {
    pub fn requires_new_turn(self) -> bool {
        matches!(
            self,
            Self::Publication | Self::ThreadFollowup | Self::CodexRecovery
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
    CodexRecovery,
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

/// Reads the one canonical private message history. Admission and recovery use LeadStore.
pub trait MessageHistoryStore: Send + Sync {
    fn read_messages(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        after: Option<MessagePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<MessageHistory>, Error>>;
}

impl MessageHistoryStore for Core {
    fn read_messages(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        after: Option<MessagePosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<MessageHistory>, Error>> {
        Box::pin(async move {
            if !(1..=MAX_MESSAGE_HISTORY_PAGE).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            self.store()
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
        })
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
            current_receipt_id, quoted_text, quoted_offset, native_turn_id, native_input_id,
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
        "codex_recovery" => RecordedPurpose::CodexRecovery,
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
            .filter(|detail| detail != super::delivery::AWAITING_NATIVE_INPUT),
        followup_batch_id: row.get(16)?,
        updated_at_ms: row.get(14)?,
    })
}

fn optional<T: std::str::FromStr>(row: &Row<'_>, index: usize) -> Result<Option<T>, Error> {
    let value: Option<String> = row.get(index)?;
    value.as_deref().map(parse).transpose()
}
