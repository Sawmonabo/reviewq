//! The session's current plan: its last plan part and the tasks the agent keeps.

use reviewq_protocol::api::transcripts::PlanTaskStatus;
use reviewq_protocol::ids::InputId;

use super::page::VisiblePart;

pub struct Plan {
    pub generation: String,
    pub entry: Option<(InputId, VisiblePart)>,
    pub tasks: Option<Vec<PlanTask>>,
}

pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub status: PlanTaskStatus,
}
