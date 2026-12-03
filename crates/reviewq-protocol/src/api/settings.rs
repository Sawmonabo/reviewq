//! Settings request and sanitized response fields. Tokens are request-only.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::ProviderId;
use crate::ids::numbers::Revision;
use crate::ids::provider::ProjectId;
use crate::ids::{PageCursor, ResourceId};
use crate::labelled;
use crate::reply::Success;

labelled!(
    /// The kind of service a connection reaches; settings keep one connection of each.
    ConnectionKind {
        GitHosting => "git_hosting",
        IssueTracker => "issue_tracker",
    }
);

/// A drafted connection: its provider, and the value of each field the provider declares, by
/// the field's key, without the secret field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ConnectionDraft {
    pub provider: ProviderId,
    pub values: BTreeMap<String, String>,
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
    pub provider: ProviderId,
    pub values: BTreeMap<String, String>,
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
    pub provider: ProviderId,
    pub values: BTreeMap<String, String>,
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
    pub connection: ConnectionDraft,
    pub token: TokenInput,
    pub project_id: ProjectId,
    pub checkout: String,
    pub agent: ProviderId,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct CheckoutSkills {
    pub settings_revision: Revision,
    pub project_id: ProjectId,
    pub checkout: String,
    pub provider: ProviderId,
    pub skills: Vec<Skill>,
}

pub type CheckoutSkillsResponse = Success<CheckoutSkills>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Disconnect {
    pub expected_revision: Revision,
    pub provider: ProviderId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SaveSettings {
    pub expected_revision: Revision,
    pub draft: SettingsDraft,
    /// Each drafted connection's token, by its provider.
    pub tokens: BTreeMap<ProviderId, TokenInput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SettingsDraft {
    /// One connection of each kind.
    pub connections: Vec<ConnectionDraft>,
    pub boards: Vec<BoardScope>,
    pub repositories: Vec<RepositoryBinding>,
    pub additional_reviewer_ids: Vec<ResourceId>,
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
    pub ticket_project_keys: Vec<String>,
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
    /// The skill each agent's launches start with; an agent without a key chooses at launch.
    pub default_skills: BTreeMap<ProviderId, Skill>,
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
    pub provider: ProviderId,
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
    /// One connection of each kind, in kind order.
    pub connections: Vec<ConnectionView>,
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

/// A connection as saved: its provider and kind, and the value of each field the provider
/// declares, by the field's key, without the secret field. A kind with nothing saved names the
/// provider of that kind and has no values.
#[derive(Serialize, schemars::JsonSchema)]
pub struct ConnectionView {
    pub provider: ProviderId,
    pub kind: ConnectionKind,
    pub values: BTreeMap<String, String>,
    pub configured: bool,
    pub identity: Option<Identity>,
}

pub type SettingsResponse = Success<SettingsView>;
pub type VerifiedConnectionResponse = Success<VerifiedConnection>;
pub type CatalogResponse = Success<CatalogResult>;
