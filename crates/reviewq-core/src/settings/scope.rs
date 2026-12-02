//! Non-secret settings identities shared by provider and persistence adapters.

use reviewq_protocol::api::settings::BoardType;

use crate::settings::workspace::BoardSelectionDraft;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Provider {
    GitLab,
    Jira,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JiraTokenType {
    Scoped,
    Unscoped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoardScope {
    pub selection: BoardSelectionDraft,
    pub label: String,
    pub board_type: BoardType,
}
