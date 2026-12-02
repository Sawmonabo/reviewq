use serde::{Deserialize, Serialize};

use crate::ids::numbers::Revision;
use crate::ids::provider::UpstreamIdDto;
use crate::reply::Success;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SprintPair {
    pub board_id: UpstreamIdDto,
    pub sprint_id: UpstreamIdDto,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct LoadSprintsRequest {
    pub expected_revision: Revision,
    #[schemars(length(min = 1, max = 32))]
    pub pairs: Vec<SprintPair>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct LoadedSprints {
    pub settings_revision: Revision,
    pub loaded_pairs: Vec<SprintPair>,
}

pub type LoadSprintsResponse = Success<LoadedSprints>;
