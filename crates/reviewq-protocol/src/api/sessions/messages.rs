use serde::Serialize;

use crate::api::sessions::DeliveryState;
use crate::api::sessions::RecordedPurpose;
use crate::ids::ReportHash;
use crate::ids::numbers::SafeCount;
use crate::ids::{ResourceId, SubmissionId, TranscriptItemId, TurnId};
use crate::reply::Page;
use crate::timestamp::Timestamp;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MessageAttachment {
    pub receipt_id: Option<ResourceId>,
    pub report_hash: Option<ReportHash>,
    pub current_receipt_id: Option<ResourceId>,
    pub quote: Option<String>,
    pub quote_offset: Option<SafeCount>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MessageHistoryItem {
    pub message_id: ResourceId,
    pub submission_id: SubmissionId,
    pub purpose: RecordedPurpose,
    pub state: DeliveryState,
    pub outcome_detail: Option<String>,
    /// A message still being delivered to an agent that fetches its messages, past the time its
    /// hand-over was due: the transcript draws it from then on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    pub followup_batch_id: Option<ResourceId>,
    pub text: String,
    pub attachment: Option<MessageAttachment>,
    pub agent_turn_id: Option<TurnId>,
    pub transcript_item_id: Option<TranscriptItemId>,
    pub service_admitted: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub type MessageHistoryPage = Page<MessageHistoryItem>;
