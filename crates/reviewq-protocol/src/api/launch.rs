//! The agent's checkout-specific catalog and review launch preparation.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api::sessions::ObservedInputDto;
use crate::api::settings::Skill;
use crate::ids::ProviderId;
use crate::ids::TranscriptGeneration;
use crate::ids::TranscriptItemId;
use crate::ids::TurnId;
use crate::ids::numbers::Revision;
use crate::ids::{GitSha, ResourceId, ReviewId, RunId, SessionKey, SubmissionId};
use crate::labelled;
use crate::reply::Success;
use crate::timestamp::Timestamp;

/// How long a launch may wait in ReviewQ's line before it is given up as expired: one day.
pub const LAUNCH_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct RunCatalogRequest {
    pub review_id: ReviewId,
    pub provider: ProviderId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct PrepareRequest {
    pub review_id: ReviewId,
    pub provider: ProviderId,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub invocation: Option<Invocation>,
    pub context: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct StartRequest {
    pub review_id: ReviewId,
    pub provider: ProviderId,
    pub expected_settings_revision: Revision,
    pub source_sha: GitSha,
    pub submission_id: SubmissionId,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub invocation: Invocation,
    pub context: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum Invocation {
    Skill {
        name: String,
        path: Option<String>,
        args: Option<String>,
    },
    Custom {
        prompt: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Catalog {
    pub review_id: ReviewId,
    pub provider: ProviderId,
    pub settings_revision: Revision,
    pub checkout: String,
    pub default_skill: Option<Skill>,
    pub models: Vec<Model>,
    pub skills: Vec<AvailableSkill>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct AvailableSkill {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub is_default: bool,
    pub default_effort: Option<String>,
    pub efforts: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Preview {
    pub review_id: ReviewId,
    pub provider: ProviderId,
    pub settings_revision: Revision,
    pub source_sha: GitSha,
    pub checkout: String,
    pub invocation: Invocation,
    pub context: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: String,
}

pub type RunCatalogResponse = Success<Catalog>;
pub type PreviewResponse = Success<Preview>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RequestEvidence {
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    pub skill_name: String,
    pub input: Option<RequestInput>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RequestInput {
    pub slot: RequestInputSlot,
    pub turn_id: TurnId,
    pub entry_id: TranscriptItemId,
    pub generation: TranscriptGeneration,
}

labelled!(
    RequestInputSlot {
        ReviewRequest => "review_request",
        SkillArguments => "skill_arguments",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct RunLaunchDetails {
    pub source_sha: GitSha,
    pub state: LaunchState,
    pub invocation: Invocation,
    pub context: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
}

labelled!(
    LaunchState {
        /// In ReviewQ's line of launches, or being checked once it has its slot: no attempt is
        /// saved yet. The line is saved, so a restart enters it again, and a launch waiting to try
        /// again after ReviewQ, the agent's host or the Git host was busy or unreachable stays
        /// here. It reads `Queued` here for the few seconds a launch holds its slot and is
        /// checked, which `start_review` and `get_review` tell an agent as "Starting".
        Queued => "queued",
        Pending => "pending",
        Confirmed => "confirmed",
        Rejected => "rejected",
        Uncertain => "uncertain",
    }
);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Receipt {
    pub review_id: ReviewId,
    pub submission_id: SubmissionId,
    pub state: LaunchState,
    pub run_id: Option<RunId>,
    pub session_key: Option<SessionKey>,
    pub agent_session_id: Option<ResourceId>,
    pub agent_job_id: Option<ResourceId>,
    pub observed_input: Option<ObservedInputDto>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// What a `Queued` launch waits out before it tries again, when a passing failure holds
    /// it, its own or another launch's on the same agent host. Absent while it only waits for
    /// a slot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
}

/// What a launch in line waits out, as far as the step that failed tells.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Waiting {
    /// A provider that was busy or out of reach: the launch's agent or the Git hosting
    /// provider.
    Provider { provider: ProviderId },
    /// ReviewQ itself was busy, such as its store.
    Reviewq,
}

pub type ReceiptResponse = Success<Receipt>;

/// A launch withdrawn from the line before it started: it left the line and nothing of it
/// runs.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Cancelled {
    pub review_id: ReviewId,
    pub submission_id: SubmissionId,
}

pub type CancelResponse = Success<Cancelled>;
