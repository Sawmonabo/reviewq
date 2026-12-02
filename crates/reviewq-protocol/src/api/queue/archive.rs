use serde::Serialize;

use crate::ids::numbers::SafeCount;
use crate::ids::provider::UpstreamIdDto;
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
    pub id: UpstreamIdDto,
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
    pub membership: ArchiveMembership,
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
