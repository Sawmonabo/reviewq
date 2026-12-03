use serde::Serialize;

use crate::ids::numbers::SafeCount;
use crate::ids::{RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId};
use crate::reply::Success;
use crate::timestamp::Timestamp;

use super::{TranscriptAvailability, TranscriptPart, TranscriptText};
use crate::api::transcripts::PlanTaskStatus;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptNavigation {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub generation: TranscriptGeneration,
    pub availability: TranscriptAvailability,
    pub reset: bool,
    pub complete: bool,
    #[serde(flatten)]
    pub page: NavigationPage,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum NavigationPage {
    Overview {
        total: SafeCount,
        groups: Vec<PromptGroup>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "TranscriptCursor")]
        next_window_cursor: Option<TranscriptCursor>,
    },
    Previews {
        items: Vec<PromptPreview>,
        next_cursor: Option<TranscriptCursor>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PromptGroup {
    pub first: SafeCount,
    pub last: SafeCount,
    pub cursor: TranscriptCursor,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PromptPreview {
    pub ordinal: SafeCount,
    pub entry_id: TranscriptItemId,
    pub timestamp: Option<Timestamp>,
    pub text: TranscriptText,
    pub locator: TranscriptCursor,
}

pub type TranscriptNavigationResponse = Success<TranscriptNavigation>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptPlan {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub generation: TranscriptGeneration,
    pub availability: TranscriptAvailability,
    pub plan: Option<PlanItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<PlanTask>")]
    pub tasks: Option<Vec<PlanTask>>,
    /// The agent's note above its tasks, when the plan was read from its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub explanation: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub status: PlanTaskStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PlanItem {
    pub entry_id: TranscriptItemId,
    pub part: TranscriptPart,
}

pub type TranscriptPlanResponse = Success<TranscriptPlan>;
