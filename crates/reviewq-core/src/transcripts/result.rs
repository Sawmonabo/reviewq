//! A session's final response, or the failure that ended its last turn.

use reviewq_protocol::ids::TurnId;

use super::page::VisibleItem;

pub struct FinalResponse {
    pub generation: String,
    pub entry: Option<VisibleItem>,
    pub failure: Option<TerminalFailure>,
}

pub struct TerminalFailure {
    pub turn: TurnId,
    pub completed_at_ms: i64,
}
