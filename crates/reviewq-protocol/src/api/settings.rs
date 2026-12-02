//! Settings request and sanitized response fields. Tokens are request-only.

use serde::{Deserialize, Serialize};

use crate::api::sessions::HostProviderDto;
use crate::ids::numbers::Revision;
use crate::ids::provider::ProjectId;
use crate::ids::{PageCursor, ResourceId};
use crate::labelled;
use crate::reply::Success;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Provider {
    Gitlab,
    Jira,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum TokenType {
    Scoped,
    Unscoped,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct GitlabDraft {
    pub origin: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct JiraDraft {
    pub site: String,
    pub email: String,
    pub token_type: TokenType,
}

#[derive(Deserialize)]
#[serde(untagged)]
#[derive(schemars::JsonSchema)]
pub enum ConnectionDraft {
    Gitlab(GitlabDraft),
    Jira(JiraDraft),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "action", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum TokenInput {
    Keep,
    Replace {
        #[schemars(length(min = 1, max = 8192))]
        value: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct TestConnection {
    pub expected_revision: Revision,
    pub provider: Provider,
    pub connection: ConnectionDraft,
    pub token: TokenInput,
}

labelled!(
    CatalogKind {
        Projects => "projects",
        Reviewers => "reviewers",
        ReviewerSuggestions => "reviewerSuggestions",
        Boards => "boards",
        Board => "board",
        Statuses => "statuses",
        Filters => "filters",
        Sprints => "sprints",
    }
);

labelled!(
    ProjectView {
        Member => "member",
        Starred => "starred",
        All => "all",
    }
);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct CatalogRequest {
    pub expected_revision: Revision,
    pub provider: Provider,
    pub connection: ConnectionDraft,
    pub token: TokenInput,
    pub kind: CatalogKind,
    pub q: Option<String>,
    pub cursor: Option<PageCursor>,
    pub board_id: Option<ResourceId>,
    pub view: Option<ProjectView>,
    #[serde(default)]
    pub states: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct CheckoutSkillsRequest {
    pub expected_revision: Revision,
    pub gitlab: GitlabDraft,
    pub token: TokenInput,
    pub project_id: ProjectId,
    pub checkout: String,
    pub provider: HostProviderDto,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CheckoutSkills {
    pub settings_revision: Revision,
    pub project_id: ProjectId,
    pub checkout: String,
    pub provider: HostProviderDto,
    pub skills: Vec<Skill>,
}

pub type CheckoutSkillsResponse = Success<CheckoutSkills>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Disconnect {
    pub expected_revision: Revision,
    pub provider: Provider,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SaveSettings {
    pub expected_revision: Revision,
    pub draft: SettingsDraft,
    pub tokens: TokenChanges,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SettingsDraft {
    pub gitlab: GitlabDraft,
    pub jira: JiraDraft,
    pub boards: Vec<BoardScope>,
    pub repositories: Vec<RepositoryBinding>,
    pub additional_reviewer_ids: Vec<ResourceId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct TokenChanges {
    pub gitlab: TokenInput,
    pub jira: TokenInput,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct BoardScope {
    pub scope_id: ResourceId,
    pub board_id: ResourceId,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: BoardType,
    pub enabled: bool,
    pub project_ids: Vec<ProjectId>,
    pub review_status_ids: Vec<ResourceId>,
    pub jira_project_keys: Vec<String>,
    pub team_filter_id: Option<ResourceId>,
    pub story_points_field: Option<String>,
}

labelled!(
    BoardType {
        Scrum => "scrum",
        Kanban => "kanban",
    }
);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct RepositoryBinding {
    pub project_id: ProjectId,
    pub path: String,
    pub checkout: Option<String>,
    pub board_selection: BoardSelection,
    pub default_skills: DefaultSkills,
}

labelled!(
    BoardSelection {
        Selected => "selected",
        Any => "any",
    }
);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct DefaultSkills {
    pub codex: Option<Skill>,
    pub claude: Option<Skill>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Skill {
    pub name: String,
    pub path: String,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct Identity {
    pub id: ResourceId,
    pub label: String,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct VerifiedConnection {
    pub provider: Provider,
    pub identity: Identity,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CatalogItem {
    pub id: ResourceId,
    pub label: String,
    pub path: Option<String>,
    pub board_id: Option<ResourceId>,
    pub state: Option<String>,
    pub board_type: Option<BoardType>,
    pub status_ids: Vec<ResourceId>,
    pub estimate_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<CatalogReviewer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_view: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CatalogReviewer {
    pub username: String,
    pub public_email: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CatalogResult {
    pub items: Vec<CatalogItem>,
    pub next_cursor: Option<PageCursor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct SettingsView {
    pub settings_revision: Revision,
    pub mode: ConnectionsState,
    pub connections: Connections,
    pub boards: Vec<BoardScope>,
    pub repositories: Vec<RepositoryBinding>,
    pub additional_reviewer_ids: Vec<ResourceId>,
}

labelled!(
    ConnectionsState {
        Setup => "setup",
        Connected => "connected",
        Disconnected => "disconnected",
    }
);

#[derive(Serialize, schemars::JsonSchema)]
pub struct Connections {
    pub gitlab: GitlabConnection,
    pub jira: JiraConnection,
}

#[derive(Default, Serialize, schemars::JsonSchema)]
pub struct GitlabConnection {
    pub origin: Option<String>,
    pub configured: bool,
    pub identity: Option<Identity>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct JiraConnection {
    pub site: Option<String>,
    pub email: Option<String>,
    pub token_type: Option<TokenType>,
    pub configured: bool,
    pub identity: Option<Identity>,
}

pub type SettingsResponse = Success<SettingsView>;
pub type VerifiedConnectionResponse = Success<VerifiedConnection>;
pub type CatalogResponse = Success<CatalogResult>;
