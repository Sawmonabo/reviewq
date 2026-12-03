//! The workspace a save asks for and the one it verified: repositories, boards and reviewers,
//! how a draft is checked, reduced, read and replaced, and its form in the API.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::api::settings::{self as dto, BoardSelection, BoardType};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection as Database, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::Settings;
use super::active::{git_hosting, issue_tracker, normalize};
use super::connections::{SavedConnections, TokenChange, resource};
use super::scope::Provider;
use super::skills::NativeSkill;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::connections::{DraftConnection, SavedConnection};
use crate::providers::git_hosting::GitHostingOrigin;
use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::providers::issue_trackers::provider::BoardScope;
use crate::sessions::identity::HostProvider;
use crate::{Core, Error, queue, rows, settings};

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

/// A subset of the already verified workspace. Only the local proof builds this value.
pub(super) struct ReducedWorkspace(WorkspaceScope);

impl ReducedWorkspace {
    pub(super) fn into_scope(self) -> WorkspaceScope {
        self.0
    }
}

/// The configured projects by origin and project ID, under the settings revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceContext {
    pub revision: Revision,
    pub projects: Vec<ConfiguredProject>,
}

impl Settings<'_> {
    /// The configured projects. A review-scoped actor is `Forbidden`.
    pub async fn workspace(&self, actor: Actor) -> Result<Snapshot<WorkspaceContext>, Error> {
        self.core
            .store()
            .read(move |tx| {
                if matches!(
                    crate::sessions::scope(tx, &actor)?,
                    crate::sessions::ReadScope::Review(_)
                ) {
                    return Err(Error::Forbidden);
                }
                snapshot(tx, context(tx)?)
            })
            .await
    }
}

/// A checkout path from the request: absolute, canonical, at most 4096 bytes and with no NUL.
pub(super) fn path(value: String) -> Result<AbsolutePath, Error> {
    if value.len() > 4096 || value.contains('\0') {
        return Err(Error::InvalidRequest);
    }
    AbsolutePath::from_canonical(value.into()).map_err(|_| Error::InvalidRequest)
}

pub(super) fn skill(value: NativeSkill) -> Result<dto::Skill, Error> {
    Ok(dto::Skill {
        name: value.name,
        path: path_text(&value.path)?,
    })
}

/// The narrowed workspace when the draft keeps both saved connections and tokens and only
/// removes from the saved workspace; `None` when the draft must be verified.
pub(super) fn local_reduction(
    core: &Core,
    current: &SavedConnections,
    expected: Revision,
    gitlab: &DraftConnection,
    jira: &DraftConnection,
    draft: &WorkspaceDraft,
) -> Result<Option<ReducedWorkspace>, Error> {
    if current.revision != expected {
        return Err(Error::StaleRevision);
    }
    for (provider, input) in [(Provider::GitLab, gitlab), (Provider::Jira, jira)] {
        if !matches!(input.token, TokenChange::Keep) {
            return Ok(None);
        }
        let normalized = normalize(core, input.connection.clone())?;
        if current
            .get(provider)
            .is_none_or(|saved| saved.account.connection != normalized)
        {
            return Ok(None);
        }
    }
    Ok(subset(&current.scope, draft))
}

/// Checks a workspace draft in today's order: the local checks, then each repository with the
/// Git hosting provider, then, when there are boards, each board with the issue tracker.
pub(super) async fn verify_workspace(
    core: &Core,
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
    let tracker = issue_tracker(core)?;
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
    let verified = git_hosting(core)?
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

/// The workspace draft from the save request.
pub(super) fn draft(
    boards: Vec<dto::BoardScope>,
    repositories: Vec<dto::RepositoryBinding>,
    additional_reviewers: Vec<ResourceId>,
) -> Result<WorkspaceDraft, Error> {
    Ok(WorkspaceDraft {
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

pub(super) fn board(value: BoardScope) -> Result<dto::BoardScope, Error> {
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

pub(super) fn repo(value: RepositoryBinding) -> Result<dto::RepositoryBinding, Error> {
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

pub(super) fn number_dtos(values: Vec<u64>) -> Result<Vec<ResourceId>, Error> {
    values
        .into_iter()
        .map(|id| resource(id.to_string()))
        .collect()
}

/// A number from the request, `InvalidRequest` when the ID is not one.
pub(super) fn number(value: &ResourceId) -> Result<u64, Error> {
    value.as_str().parse().map_err(|_| Error::InvalidRequest)
}

/// The saved workspace: repositories, boards and reviewers, each in one read.
pub(super) fn read(db: &Database) -> Result<WorkspaceScope, Error> {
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
                root: rows::path(root)?,
                common_dir: rows::path(common_dir)?,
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
pub(super) fn replace(db: &Database, origin: &str, scope: WorkspaceScope) -> Result<(), Error> {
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
    queue::prune_history(db)?;
    Ok(())
}

pub(super) fn discovery_changed(db: &Database, next: &WorkspaceScope) -> Result<bool, Error> {
    let previous = read(db)?;
    Ok(discovery(&previous) != discovery(next))
}

fn subset(current: &WorkspaceScope, draft: &WorkspaceDraft) -> Option<ReducedWorkspace> {
    let mut reviewers = draft.additional_reviewers.clone();
    let mut existing_reviewers = current.additional_reviewers.clone();
    reviewers.sort_unstable();
    existing_reviewers.sort_unstable();
    if reviewers != existing_reviewers
        || draft.repositories.len() > current.repositories.len()
        || draft.boards.len() > current.boards.len()
    {
        return None;
    }

    let mut changed = draft.repositories.len() < current.repositories.len()
        || draft.boards.len() < current.boards.len();
    let mut projects = HashSet::new();
    let mut result = WorkspaceScope {
        additional_reviewers: reviewers,
        ..WorkspaceScope::default()
    };
    for selection in &draft.repositories {
        let mut existing = current
            .repositories
            .iter()
            .find(|repo| repo.project == selection.project)?
            .clone();
        if !projects.insert(selection.project)
            || selection.board_selection != existing.board_selection
        {
            return None;
        }
        match (&selection.checkout, &existing.checkout) {
            (Some(path), Some(binding)) if *path == binding.root => {
                if selection.default_skills != existing.default_skills {
                    return None;
                }
            }
            (None, prior) if selection.default_skills == DefaultSkills::default() => {
                changed |= prior.is_some();
                existing.checkout = None;
                existing.default_skills = DefaultSkills::default();
            }
            _ => return None,
        }
        result.repositories.push(existing);
    }

    let mut seen = HashSet::new();
    for selection in &draft.boards {
        let mut existing = current
            .boards
            .iter()
            .find(|board| board.selection.board_id == selection.board_id)?
            .clone();
        if !seen.insert(selection.board_id) || (selection.enabled && !existing.selection.enabled) {
            return None;
        }
        let selected: HashSet<_> = selection.projects.iter().copied().collect();
        if selected.len() != selection.projects.len()
            || selected.iter().any(|project| {
                !projects.contains(project) || !existing.selection.projects.contains(project)
            })
        {
            return None;
        }
        changed |= existing.selection.enabled != selection.enabled
            || selected.len() < existing.selection.projects.len();
        let mut asserted = selection.clone();
        existing.selection.enabled = asserted.enabled;
        existing
            .selection
            .projects
            .retain(|project| selected.contains(project));
        existing.selection.projects.sort_unstable();
        asserted.projects.sort_unstable();
        if existing.selection != asserted {
            return None;
        }
        if existing.selection.enabled && result.projects_for(&existing).next().is_none() {
            existing.selection.enabled = false;
        }
        result.boards.push(existing);
    }
    changed.then_some(ReducedWorkspace(result))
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

fn unique<T: Eq + Hash>(items: impl Iterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    items.into_iter().all(|value| seen.insert(value))
}

fn board_draft(value: dto::BoardScope) -> Result<BoardSelectionDraft, Error> {
    Ok(BoardSelectionDraft {
        scope_id: value.scope_id.as_str().to_owned(),
        board_id: number(&value.board_id)?,
        enabled: value.enabled,
        projects: value.project_ids.into_iter().collect(),
        statuses: numbers(value.review_status_ids)?,
        jira_projects: value.jira_project_keys,
        filter: value
            .team_filter_id
            .map(|value| number(&value))
            .transpose()?,
        estimate_field: value.story_points_field,
    })
}

fn repo_draft(value: dto::RepositoryBinding) -> Result<RepositoryDraft, Error> {
    Ok(RepositoryDraft {
        project: value.project_id,
        checkout: value.checkout.map(path).transpose()?,
        board_selection: value.board_selection,
        default_skills: DefaultSkills {
            codex: value.default_skills.codex.map(skill_draft).transpose()?,
            claude: value.default_skills.claude.map(skill_draft).transpose()?,
        },
    })
}

fn skill_draft(value: dto::Skill) -> Result<NativeSkill, Error> {
    if value.name.is_empty() || value.name.len() > 256 || value.name.chars().any(char::is_control) {
        return Err(Error::InvalidRequest);
    }
    Ok(NativeSkill {
        name: value.name,
        path: path(value.path)?,
    })
}

fn numbers(values: Vec<ResourceId>) -> Result<Vec<u64>, Error> {
    values.iter().map(number).collect()
}

pub(super) fn path_text(value: &AbsolutePath) -> Result<String, Error> {
    value
        .as_path()
        .to_str()
        .map(str::to_owned)
        .ok_or(Error::Internal)
}

fn context(db: &Database) -> Result<WorkspaceContext, Error> {
    let mut statement = db.prepare_cached(
        "SELECT origin, project_id FROM settings_projects ORDER BY origin, project_id",
    )?;
    let mut rows = statement.query([])?;
    let mut projects = Vec::new();
    while let Some(row) = rows.next()? {
        let origin = GitHostingOrigin::from_canonical(
            row.get_ref(0)?.as_str().map_err(|_| Error::Internal)?,
        )
        .map_err(|_| Error::Internal)?;
        let project_id = ProjectId::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?;
        projects.push(ConfiguredProject { origin, project_id });
    }
    Ok(WorkspaceContext {
        revision: settings::revision(db)?,
        projects,
    })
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
fn read_skills(db: &Database) -> Result<HashMap<i64, DefaultSkills>, Error> {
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
            path: rows::path(row.get(3)?)?,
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
