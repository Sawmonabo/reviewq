//! Which sprints of a board each archived ticket belongs to, read from the tickets' own
//! sprint fields, a batch of keys at a time.

use std::collections::{BTreeSet, HashSet};

use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::BoardScope;
use reviewq_core::providers::shown_label;
use reviewq_core::queue::{ArchiveMembership, SprintPair};
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::SprintId;
use serde::Deserialize;
use serde_json::Value;

use super::boards::numeric_id;
use super::client::{Jira, jira_id, number};
use super::jql::scope_clauses;
use super::keys::{split_key, valid_issue_key};
use super::list_end::{Next, PageEnd, TokenTrail, next_piece};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchivePage {
    issues: Vec<ArchiveIssue>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct ArchiveIssue {
    key: String,
    fields: Value,
}

impl Jira {
    /// The sprints of `board` each of `keys` belongs to. Only sprints the board started are
    /// kept, each with its name.
    pub(super) async fn archive_board(
        &self,
        board: BoardScope,
        keys: Vec<TicketKey>,
    ) -> Result<Vec<(TicketKey, ArchiveMembership)>, Error> {
        if keys.iter().any(|key| !valid_issue_key(key.as_str())) {
            return Err(Error::InvalidRequest);
        }
        let id = number(board.selection.board_id.as_str())?;
        let (_, kind) = self.board_kind(id).await?;
        if kind != board.board_type {
            return Err(Error::Unavailable);
        }
        let mut seen = HashSet::new();
        let mut memberships = Vec::new();
        for batch in keys.chunks(100) {
            let items = self.archive_issues(&board, batch, false).await?;
            let mut local = Vec::new();
            let mut unknown = Vec::new();
            for item in items {
                let key = item
                    .key
                    .parse::<TicketKey>()
                    .map_err(|_| Error::Unavailable)?;
                if !seen.insert(key.clone()) {
                    continue;
                }
                let mut membership = ArchiveMembership::default();
                if board.board_type == BoardType::Scrum {
                    let current = item.fields.get("sprint");
                    let closed = item.fields.get("closedSprints");
                    let sprints = current
                        .filter(|value| !value.is_null())
                        .into_iter()
                        .chain(closed.and_then(Value::as_array).into_iter().flatten());
                    for sprint in sprints {
                        let Some(sprint_id) = numeric_id(&sprint["id"]) else {
                            continue;
                        };
                        if numeric_id(&sprint["originBoardId"]) != Some(id) {
                            continue;
                        }
                        let sprint_id: SprintId = jira_id(sprint_id)?;
                        if let Some(name) = sprint["name"].as_str() {
                            membership.names.insert(
                                sprint_id.clone(),
                                shown_label(name, 512, sprint_id.as_str()),
                            );
                        }
                        membership.pairs.insert(SprintPair {
                            board: board.selection.board_id.clone(),
                            sprint: sprint_id,
                        });
                    }
                    membership.complete = current.is_some() && closed.is_some();
                    if !membership.complete && membership.pairs.is_empty() {
                        unknown.push(key.clone());
                    }
                } else {
                    membership.complete = true;
                }
                local.push((key, membership));
            }
            if !unknown.is_empty() {
                let absent = self
                    .archive_issues(&board, &unknown, true)
                    .await?
                    .into_iter()
                    .map(|item| item.key)
                    .collect::<BTreeSet<_>>();
                for (key, membership) in &mut local {
                    if absent.contains(key.as_str()) {
                        membership.complete = true;
                    }
                }
            }
            memberships.extend(local);
        }
        Ok(memberships)
    }

    async fn archive_issues(
        &self,
        board: &BoardScope,
        keys: &[TicketKey],
        without_sprint: bool,
    ) -> Result<Vec<ArchiveIssue>, Error> {
        let spec = &board.selection;
        let clause = keys
            .iter()
            .map(|key| format!("\"{key}\""))
            .collect::<Vec<_>>()
            .join(",");
        let mut clauses = vec![format!("key IN ({clause})")];
        clauses.extend(scope_clauses(spec)?);
        if without_sprint {
            clauses.push("sprint IS EMPTY".to_owned());
        }
        let jql = clauses.join(" AND ");
        let route = format!("rest/software/1.0/board/{}/issue", spec.board_id);
        let mut output = Vec::new();
        let mut seen = HashSet::new();
        let mut trail = TokenTrail::default();
        let mut continuation = None;
        loop {
            let mut query = vec![
                ("jql", jql.clone()),
                ("fields", "project,sprint,closedSprints".into()),
                ("maxResults", "100".into()),
            ];
            if let Some(next) = continuation.take() {
                query.push(("nextPageToken", next));
            }
            let page: ArchivePage = self.read_page(&route, &query).await?;
            let empty = page.issues.is_empty();
            for issue in page.issues {
                let in_project = split_key(&issue.key).is_some_and(|(project, _)| {
                    issue.fields["project"]["key"].as_str() == Some(project)
                });
                if in_project
                    && keys.iter().any(|key| key.as_str() == issue.key)
                    && seen.insert(issue.key.clone())
                {
                    output.push(issue);
                }
            }
            continuation = match next_piece(PageEnd::Token {
                next: page.next_page_token,
                empty,
                trail: &mut trail,
            })? {
                Next::End => return Ok(output),
                Next::Token(next) => Some(next),
                Next::Stopped | Next::Offset => return Err(Error::Unavailable),
            };
        }
    }
}
