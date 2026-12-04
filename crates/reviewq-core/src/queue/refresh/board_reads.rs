//! The refresh's reads of one board: its projects, its tickets and, for a scrum board, its
//! active sprints with their tickets, each page staged as it arrives.

use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::provider::SprintId;
use rusqlite::params;
use serde_json::{Value, json};

use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::providers::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, ScopedSprint, ScopedTicket,
};
use crate::settings::workspace::WorkspaceScope;
use crate::{Core, Error};

/// Stages `board` under `owner`: the configured projects its tickets are matched in, its
/// tickets, and for a scrum board each active sprint with its tickets. A sprint member the
/// board list did not hold, as one that changed between the two reads, comes from the sprint
/// read, which carries the same fields. `Conflict` for a project of the board that is not
/// configured, or a sprint of another board.
pub(super) async fn stage_board(
    core: &Core,
    tracker: &dyn IssueTrackerConnection,
    owner: i64,
    scope: &WorkspaceScope,
    projects: &[ConfiguredProject],
    board: &BoardScope,
) -> Result<(), Error> {
    let board_id = board.selection.board_id.to_string();
    let linked = scope
        .projects_for(board)
        .map(|id| {
            projects
                .iter()
                .find(|project| project.project_id == *id)
                .map(|project| (project.origin.as_str().to_owned(), id.to_string()))
                .ok_or(Error::Conflict)
        })
        .collect::<Result<Vec<_>, _>>()?;
    {
        let board_id = board_id.clone();
        core.store()
            .write(move |tx| {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO staged_board_projects(owner,board_id,origin,project_id)
                     VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
                )?;
                for (origin, project) in &linked {
                    insert.execute(params![owner, board_id, origin, project])?;
                }
                Ok::<_, Error>(())
            })
            .await?;
    }
    stage_tickets(core, tracker, owner, board, None).await?;
    if board.board_type != BoardType::Scrum {
        return Ok(());
    }
    let mut position = None;
    loop {
        let page = tracker
            .sprints(board.selection.board_id.clone(), position, false)
            .await?;
        for sprint in page.items {
            if sprint.board != board.selection.board_id {
                return Err(Error::Conflict);
            }
            // A sprint listed again is read once.
            if stage_sprint(core, owner, &sprint).await? {
                stage_tickets(core, tracker, owner, board, Some(sprint.id)).await?;
            }
        }
        let Some(next) = page.next else {
            return Ok(());
        };
        position = Some(next);
    }
}

/// Stages `sprint`, and says whether it was not staged before.
async fn stage_sprint(core: &Core, owner: i64, sprint: &ScopedSprint) -> Result<bool, Error> {
    let row = (
        sprint.board.to_string(),
        sprint.id.to_string(),
        sprint.label.clone(),
        sprint.active,
    );
    core.store()
        .write(move |tx| {
            let (board, id, label, active) = row;
            Ok(tx
                .prepare_cached(
                    "INSERT INTO staged_sprints(owner,board_id,sprint_id,label,active)
                     VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
                )?
                .execute(params![owner, board, id, label, active])?
                == 1)
        })
        .await
}

/// Stages the tickets of `board`, or of its `sprint`, a page at a time: a ticket staged before
/// keeps what was staged, and a sprint's tickets are staged as its members.
async fn stage_tickets(
    core: &Core,
    tracker: &dyn IssueTrackerConnection,
    owner: i64,
    board: &BoardScope,
    sprint: Option<SprintId>,
) -> Result<(), Error> {
    let board_id = board.selection.board_id.to_string();
    let mut next = None;
    loop {
        let page = tracker
            .issues(board.clone(), sprint.clone(), next, 100)
            .await?;
        let (board_id, sprint_id) = (board_id.clone(), sprint.as_ref().map(SprintId::to_string));
        let tickets = Value::Array(page.items.iter().map(ticket_json).collect()).to_string();
        core.store()
            .write(move |tx| {
                tx.prepare_cached(
                    "INSERT INTO staged_issues(owner,board_id,ticket_key,title,project_key,status_id,
                       status,assignee,priority,estimate,estimate_warning)
                     SELECT ?1,?2,t.value->>'key',t.value->>'title',t.value->>'project',
                       t.value->>'statusId',t.value->>'status',t.value->>'assignee',
                       t.value->>'priority',t.value->>'estimate',t.value->>'estimateWarning'
                     FROM json_each(?3) t WHERE true ON CONFLICT DO NOTHING",
                )?
                .execute(params![owner, board_id, tickets])?;
                if let Some(sprint) = &sprint_id {
                    tx.prepare_cached(
                        "INSERT INTO staged_issue_sprints(owner,board_id,ticket_key,sprint_id)
                         SELECT ?1,?2,t.value->>'key',?4 FROM json_each(?3) t
                         WHERE true ON CONFLICT DO NOTHING",
                    )?
                    .execute(params![owner, board_id, tickets, sprint])?;
                }
                Ok::<_, Error>(())
            })
            .await?;
        let Some(position) = page.continuation else {
            return Ok(());
        };
        next = Some(position);
    }
}

/// One ticket as [`stage_tickets`] reads it.
fn ticket_json(ticket: &ScopedTicket) -> Value {
    let ScopedTicket {
        key,
        title,
        project,
        status_id,
        status,
        assignee,
        priority,
        estimate,
        estimate_warning,
    } = ticket;
    json!({
        "key": key.as_str(),
        "title": title,
        "project": project,
        "statusId": status_id.as_str(),
        "status": status,
        "assignee": assignee,
        "priority": priority,
        "estimate": estimate,
        "estimateWarning": estimate_warning,
    })
}
