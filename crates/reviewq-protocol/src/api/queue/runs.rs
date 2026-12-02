use serde::Serialize;

use crate::ids::RunId;
use crate::ids::numbers::SafeCount;
use crate::reply::{Page, Success};

use super::MergeRequestRow;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RunCard {
    #[serde(flatten)]
    pub review: MergeRequestRow,
    pub run_ids: Vec<RunId>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RunCards {
    #[serde(flatten)]
    pub page: Page<RunCard>,
    pub stage_counts: StageCounts,
    pub total_matching: SafeCount,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct StageCounts {
    pub needs_input: SafeCount,
    pub working: SafeCount,
    pub waiting: SafeCount,
    pub archived: SafeCount,
}

pub type RunCardsResponse = Success<RunCards>;
