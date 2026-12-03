//! JQL, Jira's query language: the clauses that keep a search inside a board's scope.

use reviewq_core::Error;
use reviewq_core::settings::workspace::BoardSelectionDraft;

use super::client::number;
use super::keys::valid_project;

/// `project IN ("A","B")` when the board names project keys, then `filter = N` when it names
/// a filter. A bad key or filter ID is `InvalidRequest`.
pub(super) fn scope_clauses(board: &BoardSelectionDraft) -> Result<Vec<String>, Error> {
    let mut clauses = Vec::new();
    if !board.ticket_project_keys.is_empty() {
        if board
            .ticket_project_keys
            .iter()
            .any(|key| !valid_project(key))
        {
            return Err(Error::InvalidRequest);
        }
        let projects = board
            .ticket_project_keys
            .iter()
            .map(|key| format!("\"{key}\""))
            .collect::<Vec<_>>();
        clauses.push(format!("project IN ({})", projects.join(",")));
    }
    if let Some(filter) = &board.filter {
        let filter = number(filter.as_str()).map_err(|_| Error::InvalidRequest)?;
        clauses.push(format!("filter = {filter}"));
    }
    Ok(clauses)
}
