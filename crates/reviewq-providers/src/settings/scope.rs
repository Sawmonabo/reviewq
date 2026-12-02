use std::collections::HashSet;

use reviewq_core::Error;
use reviewq_core::providers::connections::SavedConnection;
use reviewq_core::providers::issue_trackers::provider::BoardScope;
use reviewq_core::settings::workspace::{
    MAX_CONFIGURED_BOARDS, MAX_CONFIGURED_REPOSITORIES, RepositoryDraft, WorkspaceDraft,
    WorkspaceScope,
};

use super::SourceAccounts;

impl SourceAccounts {
    pub(super) async fn validate_workspace(
        &self,
        gitlab: &SavedConnection,
        jira: &SavedConnection,
        draft: WorkspaceDraft,
    ) -> Result<WorkspaceScope, Error> {
        let WorkspaceDraft {
            boards,
            repositories,
            additional_reviewers,
        } = &draft;
        if repositories.len() > MAX_CONFIGURED_REPOSITORIES
            || boards.len() > MAX_CONFIGURED_BOARDS
            || additional_reviewers.len() > 256
            || additional_reviewers.iter().any(|id| !valid_id(*id))
            || !unique(additional_reviewers.iter().copied())
            || !unique(repositories.iter().map(|repo| repo.project))
            || !unique(boards.iter().map(|board| board.board_id))
            || !unique(boards.iter().map(|board| board.scope_id.as_str()))
        {
            return Err(Error::InvalidRequest);
        }
        let configured = repositories
            .iter()
            .map(|repo| repo.project)
            .collect::<HashSet<_>>();
        let tracker = self.jira()?;
        for board in boards {
            if !valid_id(board.board_id)
                || board.scope_id.is_empty()
                || board.scope_id.len() > 512
                || board.scope_id.chars().any(char::is_control)
                || board
                    .projects
                    .iter()
                    .any(|project| !configured.contains(project))
                || !unique(board.projects.iter().copied())
                || board.statuses.len() > 100
                || board.statuses.iter().any(|status| !valid_id(*status))
                || !unique(board.statuses.iter().copied())
                || board.jira_projects.len() > 100
                || !tracker.valid_board_fields(board)
                || !unique(board.jira_projects.iter())
                || board.filter.is_some_and(|id| !valid_id(id))
            {
                return Err(Error::InvalidRequest);
            }
        }
        let verified = self
            .gitlab()?
            .verify_projects(gitlab, &draft, &skill_rule)
            .await?;
        let mut scope = WorkspaceScope {
            repositories: verified.repositories,
            ..WorkspaceScope::default()
        };
        if !draft.boards.is_empty() {
            let boards = {
                let rule = |board: &BoardScope| enabled_rule(&scope, board);
                tracker.verify_boards(jira, &draft, &rule).await?.boards
            };
            scope.boards = boards;
        }
        scope.additional_reviewers = draft.additional_reviewers;
        Ok(scope)
    }
}

/// A repository without a checkout has no default skill: a skill runs in the checkout.
fn skill_rule(repo: &RepositoryDraft) -> Result<(), Error> {
    if repo.default_skills.codex.is_some() || repo.default_skills.claude.is_some() {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

/// An enabled board needs statuses and at least one configured project.
fn enabled_rule(scope: &WorkspaceScope, board: &BoardScope) -> Result<(), Error> {
    if board.selection.statuses.is_empty() || scope.projects_for(board).next().is_none() {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

fn valid_id(id: u64) -> bool {
    (1..=i64::MAX as u64).contains(&id)
}

fn unique<T: Eq + std::hash::Hash>(items: impl Iterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    items.into_iter().all(|value| seen.insert(value))
}
