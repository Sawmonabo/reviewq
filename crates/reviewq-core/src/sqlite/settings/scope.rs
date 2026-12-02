use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::api::settings::{BoardSelection, BoardType};
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::issue_trackers::provider::BoardScope;
use crate::rows::path;
use crate::settings::NativeSkill;
use crate::settings::workspace::{
    BoardSelectionDraft, CheckoutBinding, DefaultSkills, RepositoryBinding, WorkspaceScope,
};

pub(crate) fn read(db: &Connection) -> Result<WorkspaceScope, Error> {
    let mut skills = read_skills(db)?;
    let mut query = db.prepare_cached(
        "SELECT project_id,path,checkout,common_dir,board_selection
         FROM settings_repositories ORDER BY project_id",
    )?;
    let mut rows = query.query([])?;
    let mut repositories = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        let checkout = match (
            row.get::<_, Option<Vec<u8>>>(2)?,
            row.get::<_, Option<Vec<u8>>>(3)?,
        ) {
            (Some(root), Some(common_dir)) => Some(CheckoutBinding {
                root: path(root)?,
                common_dir: path(common_dir)?,
            }),
            (None, None) => None,
            _ => return Err(Error::Internal),
        };
        let default_skills = skills.remove(&id).unwrap_or_default();
        if checkout.is_none() && default_skills != DefaultSkills::default() {
            return Err(Error::Internal);
        }
        repositories.push(RepositoryBinding {
            project: project(id)?,
            path: row.get(1)?,
            checkout,
            board_selection: match row.get::<_, String>(4)?.as_str() {
                "selected" => BoardSelection::Selected,
                "any" => BoardSelection::Any,
                _ => return Err(Error::Internal),
            },
            default_skills,
        });
    }
    let mut query = db.prepare_cached(
        "SELECT scope_id,board_id,label,kind,enabled,projects,statuses,issue_tracker_projects,
            filter_id,estimate_field FROM settings_boards ORDER BY board_id",
    )?;
    let mut rows = query.query([])?;
    let mut boards = Vec::new();
    while let Some(row) = rows.next()? {
        let projects = decode::<Vec<i64>>(row, 5)?
            .into_iter()
            .map(project)
            .collect::<Result<Vec<_>, _>>()?;
        boards.push(BoardScope {
            label: row.get(2)?,
            board_type: match row.get::<_, String>(3)?.as_str() {
                "scrum" => BoardType::Scrum,
                "kanban" => BoardType::Kanban,
                _ => return Err(Error::Internal),
            },
            selection: BoardSelectionDraft {
                scope_id: row.get(0)?,
                board_id: positive(row.get(1)?)?,
                enabled: row.get(4)?,
                projects,
                statuses: decode(row, 6)?,
                jira_projects: decode(row, 7)?,
                filter: row.get::<_, Option<i64>>(8)?.map(positive).transpose()?,
                estimate_field: row.get(9)?,
            },
        });
    }
    let additional_reviewers = db
        .prepare_cached("SELECT reviewer_id FROM settings_reviewers ORDER BY reviewer_id")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .map(|id| positive(id?))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(WorkspaceScope {
        boards,
        repositories,
        additional_reviewers,
    })
}

/// Replaces the workspace. A default skill needs a checkout: a repository with skills and no
/// checkout is refused as `Internal`, the answer the table's own check gave before the skills
/// had a table of their own.
pub(crate) fn replace(db: &Connection, origin: &str, scope: WorkspaceScope) -> Result<(), Error> {
    db.execute_batch(
        "DELETE FROM settings_repository_skills;
         DELETE FROM settings_repositories;
         DELETE FROM settings_boards;
         DELETE FROM settings_reviewers;
         DELETE FROM settings_projects;",
    )?;
    for repo in scope.repositories {
        let id = repo.project.as_sqlite_integer();
        let (checkout, common) = repo.checkout.as_ref().map_or((None, None), |binding| {
            (Some(bytes(&binding.root)), Some(bytes(&binding.common_dir)))
        });
        if repo.checkout.is_none() && repo.default_skills != DefaultSkills::default() {
            return Err(Error::Internal);
        }
        let selection = match repo.board_selection {
            BoardSelection::Selected => "selected",
            BoardSelection::Any => "any",
        };
        db.execute(
            "INSERT INTO settings_repositories(project_id,path,checkout,common_dir,board_selection)
             VALUES (?1,?2,?3,?4,?5)",
            params![id, repo.path, checkout, common, selection],
        )?;
        for (agent, skill) in [
            (HostProvider::Codex, repo.default_skills.codex.as_ref()),
            (HostProvider::Claude, repo.default_skills.claude.as_ref()),
        ] {
            if let Some(skill) = skill {
                db.execute(
                    "INSERT INTO settings_repository_skills(project_id,provider,skill,skill_path)
                     VALUES (?1,?2,?3,?4)",
                    params![id, agent.as_str(), skill.name, bytes(&skill.path)],
                )?;
            }
        }
        db.execute(
            "INSERT INTO settings_projects(origin,project_id) VALUES (?1,?2)",
            params![origin, id],
        )?;
    }
    for board in scope.boards {
        let selection = board.selection;
        let projects = selection
            .projects
            .into_iter()
            .map(ProjectId::as_sqlite_integer)
            .collect::<Vec<_>>();
        let kind = match board.board_type {
            BoardType::Scrum => "scrum",
            BoardType::Kanban => "kanban",
        };
        db.execute(
            "INSERT INTO settings_boards(scope_id,board_id,label,kind,enabled,projects,statuses,
                issue_tracker_projects,filter_id,estimate_field)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                selection.scope_id,
                integer(selection.board_id)?,
                board.label,
                kind,
                selection.enabled,
                encode(&projects)?,
                encode(&selection.statuses)?,
                encode(&selection.jira_projects)?,
                selection.filter.map(integer).transpose()?,
                selection.estimate_field,
            ],
        )?;
    }
    for reviewer in scope.additional_reviewers {
        db.execute(
            "INSERT INTO settings_reviewers(reviewer_id) VALUES (?1)",
            [integer(reviewer)?],
        )?;
    }
    db.execute(
        "DELETE FROM source_history_projects AS h WHERE NOT EXISTS(
            SELECT 1 FROM settings_projects p WHERE (p.origin,p.project_id)=(h.origin,h.project_id))",
        [],
    )?;
    Ok(())
}

pub(crate) fn discovery_changed(db: &Connection, next: &WorkspaceScope) -> Result<bool, Error> {
    let previous = read(db)?;
    Ok(discovery(&previous) != discovery(next))
}

fn discovery(scope: &WorkspaceScope) -> Vec<(BoardSelectionDraft, BoardType)> {
    let mut selection: Vec<_> = scope
        .boards
        .iter()
        .filter(|board| board.selection.enabled)
        .map(|board| {
            let mut terms = board.selection.clone();
            terms.projects = scope.projects_for(board).collect();
            terms.projects.sort_unstable();
            terms.statuses.sort_unstable();
            terms.jira_projects.sort_unstable();
            (terms, board.board_type)
        })
        .collect();
    selection.sort_unstable_by_key(|item| item.0.board_id);
    selection
}

/// Every repository's default skills by project, in one read for all repositories.
fn read_skills(db: &Connection) -> Result<HashMap<i64, DefaultSkills>, Error> {
    let mut query = db.prepare_cached(
        "SELECT project_id,provider,skill,skill_path FROM settings_repository_skills",
    )?;
    let mut rows = query.query([])?;
    let mut skills = HashMap::<i64, DefaultSkills>::new();
    while let Some(row) = rows.next()? {
        let repository = skills.entry(row.get(0)?).or_default();
        let slot = match row.get::<_, String>(1)?.parse::<HostProvider>() {
            Ok(HostProvider::Codex) => &mut repository.codex,
            Ok(HostProvider::Claude) => &mut repository.claude,
            Err(_) => return Err(Error::Internal),
        };
        *slot = Some(NativeSkill {
            name: row.get(2)?,
            path: path(row.get(3)?)?,
        });
    }
    Ok(skills)
}

fn bytes(path: &AbsolutePath) -> &[u8] {
    path.as_path().as_os_str().as_bytes()
}

fn project(id: i64) -> Result<ProjectId, Error> {
    ProjectId::try_from(id).map_err(|_| Error::Internal)
}

fn positive(id: i64) -> Result<u64, Error> {
    u64::try_from(id)
        .ok()
        .filter(|id| *id > 0)
        .ok_or(Error::Internal)
}

fn integer(id: u64) -> Result<i64, Error> {
    i64::try_from(id)
        .ok()
        .filter(|id| *id > 0)
        .ok_or(Error::InvalidRequest)
}

fn encode(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Internal)
}

fn decode<T: DeserializeOwned>(row: &Row<'_>, col: usize) -> Result<T, Error> {
    serde_json::from_str(&row.get::<_, String>(col)?).map_err(|_| Error::Internal)
}
