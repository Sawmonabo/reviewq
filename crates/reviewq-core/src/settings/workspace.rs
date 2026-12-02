//! The workspace a save asks for and the one it verified: repositories, boards and reviewers.

use reviewq_protocol::api::settings::BoardSelection;
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::fs::AbsolutePath;

use crate::providers::issue_trackers::provider::BoardScope;
use crate::settings::NativeSkill;

pub const MAX_CONFIGURED_BOARDS: usize = 128;
pub const MAX_CONFIGURED_REPOSITORIES: usize = 256;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceScope {
    pub boards: Vec<BoardScope>,
    pub repositories: Vec<RepositoryBinding>,
    pub additional_reviewers: Vec<u64>,
}

impl WorkspaceScope {
    /// Evaluates the board's explicit selections together with Any tracked board repositories.
    pub fn projects_for(&self, board: &BoardScope) -> impl Iterator<Item = ProjectId> {
        self.repositories
            .iter()
            .filter(move |repo| {
                repo.board_selection == BoardSelection::Any
                    || board.selection.projects.contains(&repo.project)
            })
            .map(|repo| repo.project)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceDraft {
    pub boards: Vec<BoardSelectionDraft>,
    pub repositories: Vec<RepositoryDraft>,
    pub additional_reviewers: Vec<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryBinding {
    pub project: ProjectId,
    pub path: String,
    pub checkout: Option<CheckoutBinding>,
    pub board_selection: BoardSelection,
    pub default_skills: DefaultSkills,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryDraft {
    pub project: ProjectId,
    pub checkout: Option<AbsolutePath>,
    pub board_selection: BoardSelection,
    pub default_skills: DefaultSkills,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckoutBinding {
    pub root: AbsolutePath,
    pub common_dir: AbsolutePath,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoardSelectionDraft {
    pub scope_id: String,
    pub board_id: u64,
    pub enabled: bool,
    pub projects: Vec<ProjectId>,
    pub statuses: Vec<u64>,
    pub jira_projects: Vec<String>,
    pub filter: Option<u64>,
    pub estimate_field: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DefaultSkills {
    pub codex: Option<NativeSkill>,
    pub claude: Option<NativeSkill>,
}
