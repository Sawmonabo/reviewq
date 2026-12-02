use reviewq_core::Error;
use reviewq_protocol::api::settings as dto;
use reviewq_protocol::ids::ResourceId;
use reviewq_utils::fs::AbsolutePath;

use super::{parse, resource};

pub(super) fn draft(
    boards: Vec<dto::BoardScope>,
    repositories: Vec<dto::RepositoryBinding>,
    additional_reviewers: Vec<ResourceId>,
) -> Result<reviewq_core::settings::workspace::WorkspaceDraft, Error> {
    Ok(reviewq_core::settings::workspace::WorkspaceDraft {
        boards: boards
            .into_iter()
            .map(board_draft)
            .collect::<Result<_, _>>()?,
        repositories: repositories
            .into_iter()
            .map(repo_draft)
            .collect::<Result<_, _>>()?,
        additional_reviewers: numbers(additional_reviewers)?,
    })
}

fn board_draft(
    value: dto::BoardScope,
) -> Result<reviewq_core::settings::workspace::BoardSelectionDraft, Error> {
    Ok(reviewq_core::settings::workspace::BoardSelectionDraft {
        scope_id: value.scope_id.as_str().to_owned(),
        board_id: parse(value.board_id.as_str())?,
        enabled: value.enabled,
        projects: value.project_ids.into_iter().collect(),
        statuses: numbers(value.review_status_ids)?,
        jira_projects: value.jira_project_keys,
        filter: value
            .team_filter_id
            .map(|value| parse(value.as_str()))
            .transpose()?,
        estimate_field: value.story_points_field,
    })
}

fn repo_draft(
    value: dto::RepositoryBinding,
) -> Result<reviewq_core::settings::workspace::RepositoryDraft, Error> {
    Ok(reviewq_core::settings::workspace::RepositoryDraft {
        project: value.project_id,
        checkout: value.checkout.map(path).transpose()?,
        board_selection: value.board_selection,
        default_skills: reviewq_core::settings::workspace::DefaultSkills {
            codex: value.default_skills.codex.map(skill_draft).transpose()?,
            claude: value.default_skills.claude.map(skill_draft).transpose()?,
        },
    })
}

pub(super) fn path(value: String) -> Result<AbsolutePath, Error> {
    if value.len() > 4096 || value.contains('\0') {
        return Err(Error::InvalidRequest);
    }
    AbsolutePath::from_canonical(value.into()).map_err(|_| Error::InvalidRequest)
}

fn skill_draft(value: dto::Skill) -> Result<reviewq_core::settings::NativeSkill, Error> {
    if value.name.is_empty() || value.name.len() > 256 || value.name.chars().any(char::is_control) {
        return Err(Error::InvalidRequest);
    }
    Ok(reviewq_core::settings::NativeSkill {
        name: value.name,
        path: path(value.path)?,
    })
}

fn numbers(values: Vec<ResourceId>) -> Result<Vec<u64>, Error> {
    values
        .into_iter()
        .map(|value| parse(value.as_str()))
        .collect()
}

pub(super) fn board(
    value: reviewq_core::providers::issue_trackers::provider::BoardScope,
) -> Result<dto::BoardScope, Error> {
    let selection = value.selection;
    Ok(dto::BoardScope {
        scope_id: resource(selection.scope_id)?,
        board_id: resource(selection.board_id.to_string())?,
        name: value.label,
        kind: value.board_type,
        enabled: selection.enabled,
        project_ids: selection.projects.into_iter().collect(),
        review_status_ids: number_dtos(selection.statuses)?,
        jira_project_keys: selection.jira_projects,
        team_filter_id: selection
            .filter
            .map(|id| resource(id.to_string()))
            .transpose()?,
        story_points_field: selection.estimate_field,
    })
}

pub(super) fn repo(
    value: reviewq_core::settings::workspace::RepositoryBinding,
) -> Result<dto::RepositoryBinding, Error> {
    Ok(dto::RepositoryBinding {
        project_id: value.project,
        path: value.path,
        checkout: value
            .checkout
            .map(|binding| path_text(&binding.root))
            .transpose()?,
        board_selection: value.board_selection,
        default_skills: dto::DefaultSkills {
            codex: value.default_skills.codex.map(skill).transpose()?,
            claude: value.default_skills.claude.map(skill).transpose()?,
        },
    })
}

pub(super) fn skill(value: reviewq_core::settings::NativeSkill) -> Result<dto::Skill, Error> {
    Ok(dto::Skill {
        name: value.name,
        path: path_text(&value.path)?,
    })
}

fn path_text(value: &AbsolutePath) -> Result<String, Error> {
    value
        .as_path()
        .to_str()
        .map(str::to_owned)
        .ok_or(Error::Internal)
}

pub(super) fn number_dtos(values: Vec<u64>) -> Result<Vec<ResourceId>, Error> {
    values
        .into_iter()
        .map(|id| resource(id.to_string()))
        .collect()
}
