use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::api::sessions::InterruptOutcome;
use crate::api::sessions::Kind;
use crate::api::sessions::RecoveryState;
use crate::ids::ProviderId;
use crate::ids::RunId;
use crate::ids::SessionKey;
use crate::ids::numbers::Revision;
use crate::ids::{ResourceId, TurnId};
use crate::reply::Success;
use crate::timestamp::Timestamp;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RecoveryPreferences {
    pub revision: Revision,
    /// Whether ReviewQ resumes an interrupted review by itself, for each agent that can
    /// recover a lost session.
    pub auto_resume: BTreeMap<ProviderId, bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SavePreferences {
    pub expected_revision: Revision,
    /// One entry for each agent that can recover a lost session.
    pub auto_resume: BTreeMap<ProviderId, bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct CancelRecovery {
    pub episode_id: ResourceId,
    pub expected_revision: Revision,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct InterruptRequest {
    pub expected_turn_id: TurnId,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Episode {
    pub episode_id: ResourceId,
    pub revision: Revision,
    pub failed_turn_id: TurnId,
    pub kind: Kind,
    pub state: RecoveryState,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<Timestamp>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct InterruptReceipt {
    pub turn_id: TurnId,
    pub state: InterruptOutcome,
}

pub type RecoveryPreferencesResponse = Success<RecoveryPreferences>;
pub type RecoveryStateResponse = Success<Option<Episode>>;
pub type CancelRecoveryResponse = Success<Episode>;
pub type InterruptResponse = Success<InterruptReceipt>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct InterruptTarget {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub turn_id: Option<TurnId>,
}

pub type InterruptTargetResponse = Success<InterruptTarget>;
