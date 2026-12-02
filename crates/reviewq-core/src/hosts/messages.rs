use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{
    InputId, MessageId, ReceiptId, ReportHash, ResourceId, RunId, SessionKey, SubmissionId, TurnId,
};
use sha2::{Digest, Sha256};

use super::DeliveryState;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;

pub const MAX_MESSAGE_HISTORY_PAGE: u16 = 20;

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
