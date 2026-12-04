use serde::Serialize;

use crate::ids::numbers::SafeCount;
use crate::ids::provider::{BoardId, SprintId};
use crate::reply::{Page, Success};
use crate::timestamp::Timestamp;

use crate::api::queue::ArchiveDate;
use crate::api::queue::ArchiveMembership;
use crate::api::queue::runs::RunCard;
use crate::api::queue::sprints::SprintPair;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ArchiveBoard {
    pub id: BoardId,
    pub label: String,
    pub available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ArchiveItem {
    #[serde(flatten)]
    pub card: RunCard,
    pub latest_matching_review_at: Option<Timestamp>,
    pub date_source: Option<ArchiveDate>,
    pub sprint_pairs: Vec<SprintPair>,
    /// The name the issue tracker gives each of these sprints it named.
    pub sprint_names: Vec<ArchiveSprintName>,
    pub membership: ArchiveMembership,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ArchiveSprintName {
    pub board_id: BoardId,
    pub sprint_id: SprintId,
    pub name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ArchivePage {
    #[serde(flatten)]
    pub page: Page<ArchiveItem>,
    pub total_archived: SafeCount,
    pub total_matching: SafeCount,
    pub boards: Vec<ArchiveBoard>,
}

pub type ArchivePageResponse = Success<ArchivePage>;

/// The archive page's query, as the route reads it from the address.
pub struct ArchiveRequest {
    /// The search text as the address gives it.
    pub q: String,
    /// `fromInclusive`, in Unix milliseconds.
    pub from_inclusive_ms: Option<i64>,
    /// `untilExclusive`, in Unix milliseconds.
    pub until_exclusive_ms: Option<i64>,
    pub sprint_pairs: Vec<SprintPair>,
    pub limit: u16,
    pub cursor: Option<String>,
}
