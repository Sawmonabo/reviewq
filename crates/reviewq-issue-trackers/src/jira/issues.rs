//! Jira as an open issue tracker connection: board issue pages, and the reads the queue and
//! the ticket view make through the connection.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{
    BoardScope, CommentOrder, IssueTrackerConnection, ScopedTicket, SprintPage, TicketCommentPage,
    TicketIdentity, TicketOpening, TicketPage,
};
use reviewq_core::providers::safe_label;
use reviewq_core::queue::ArchiveMembership;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::{BoardId, IssueId, SprintId, StatusId};
use reviewq_utils::text::bounded_line;
use serde::Deserialize;
use serde_json::Value;

use super::boards::{numeric_id, valid_estimate_field};
use super::client::{Jira, METADATA_LIMIT, jira_id, number, valid_id};
use super::jql::scope_clauses;
use super::keys::{split_key, valid_issue_key};
use super::tickets::estimate;

/// The longest next page token ReviewQ passes back to Jira.
const MAX_PAGE_TOKEN_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    issues: Vec<Issue>,
    next_page_token: Option<String>,
    is_last: Option<bool>,
}

#[derive(Deserialize)]
struct Issue {
    key: String,
    fields: Value,
}

impl IssueTrackerConnection for Jira {
    fn archive_memberships(
        &self,
        board: BoardScope,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<Vec<(TicketKey, ArchiveMembership)>, Error>> {
        Box::pin(self.archive_board(board, keys))
    }

    fn issue_identity(
        &self,
        key: TicketKey,
    ) -> BoxFuture<'_, Result<Option<TicketIdentity>, Error>> {
        Box::pin(async move {
            match self.ticket_identity(key).await {
                Ok(ticket) => Ok(Some(ticket)),
                Err(Error::NotFound) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    fn issue_detail(
        &self,
        key: TicketKey,
        estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketOpening, Error>> {
        Box::pin(self.ticket_detail(key, estimate_fields, limit, order))
    }

    fn issue_comments(
        &self,
        key: TicketKey,
        expected_issue: IssueId,
        offset: u32,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketCommentPage, Error>> {
        Box::pin(self.authorized_comments(key, expected_issue, offset, limit, order))
    }

    fn invalidate_issue_details(&self, key: Option<&TicketKey>) {
        match key {
            Some(key) => self.ticket_cache.remove(key),
            None => self.ticket_cache.clear(),
        }
    }

    fn sprints(
        &self,
        board: BoardId,
        offset: u32,
        include_closed: bool,
    ) -> BoxFuture<'_, Result<SprintPage, Error>> {
        Box::pin(async move {
            self.sprint_page(number(board.as_str())?, offset, include_closed)
                .await
        })
    }

    fn issues(
        &self,
        board: BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<String>,
        limit: u16,
    ) -> BoxFuture<'_, Result<TicketPage, Error>> {
        Box::pin(async move { self.issue_page(&board, sprint, continuation, limit).await })
    }

    fn rate_pause(&self) -> Duration {
        self.http.paused_for(&self.api)
    }
}

impl Jira {
    /// One page of `board`'s issues in its statuses and scope, from `sprint` when given.
    pub(super) async fn issue_page(
        &self,
        board: &BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<String>,
        limit: u16,
    ) -> Result<TicketPage, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let spec = &board.selection;
        let board_id = number(spec.board_id.as_str()).map_err(|_| Error::InvalidRequest)?;
        let sprint = sprint
            .map(|id| number(id.as_str()).map_err(|_| Error::InvalidRequest))
            .transpose()?;
        let route = match sprint {
            Some(id) if board.board_type == BoardType::Scrum => {
                format!("rest/software/1.0/board/{board_id}/sprint/{id}/issue")
            }
            Some(_) => return Err(Error::InvalidRequest),
            None => format!("rest/software/1.0/board/{board_id}/issue"),
        };
        let statuses = status_numbers(&spec.statuses)?;
        let mut clauses = vec![format!("status IN ({})", join_ids(&statuses)?)];
        clauses.extend(scope_clauses(spec)?);
        let mut fields = "summary,project,status,assignee,priority".to_owned();
        if let Some(estimate) = &spec.estimate_field {
            if !valid_estimate_field(estimate) {
                return Err(Error::InvalidRequest);
            }
            fields.push(',');
            fields.push_str(estimate);
        }
        let mut parameters = vec![
            ("jql", clauses.join(" AND ")),
            ("fields", fields),
            ("maxResults", limit.to_string()),
        ];
        if let Some(next) = &continuation {
            validate_token(next)?;
            parameters.push(("nextPageToken", next.clone()));
        }
        let result: Page = self.read(&route, &parameters, METADATA_LIMIT).await?;
        if result.issues.len() > usize::from(limit)
            || !next_page_agrees(
                result.is_last,
                result.next_page_token.is_some(),
                result.issues.is_empty(),
            )
        {
            return Err(Error::Unavailable);
        }
        if let Some(token) = &result.next_page_token {
            validate_token(token)?;
            if continuation.as_ref() == Some(token) {
                return Err(Error::Unavailable);
            }
        }
        let mut keys = HashSet::new();
        let mut items = Vec::with_capacity(result.issues.len());
        for issue in result.issues {
            let fields = issue.fields;
            let project = safe_label(
                fields["project"]["key"]
                    .as_str()
                    .ok_or(Error::Unavailable)?,
                100,
            )?;
            let (prefix, _) = split_key(&issue.key).ok_or(Error::Unavailable)?;
            if prefix != project || !valid_issue_key(&issue.key) {
                return Err(Error::Conflict);
            }
            let key = issue.key.parse().map_err(|_| Error::Unavailable)?;
            if !keys.insert(issue.key) {
                return Err(Error::Unavailable);
            }
            let status_id = numeric_id(&fields["status"]["id"]).ok_or(Error::Unavailable)?;
            if !statuses.contains(&status_id)
                || (!spec.ticket_project_keys.is_empty()
                    && !spec.ticket_project_keys.contains(&project))
            {
                return Err(Error::Conflict);
            }
            let (estimate, estimate_warning) = estimate(&fields, spec.estimate_field.as_slice());
            items.push(ScopedTicket {
                key,
                project,
                status_id: jira_id(status_id)?,
                estimate,
                estimate_warning: estimate_warning.map(str::to_owned),
                title: safe_label(fields["summary"].as_str().ok_or(Error::Unavailable)?, 4096)?,
                status: safe_label(
                    fields["status"]["name"]
                        .as_str()
                        .ok_or(Error::Unavailable)?,
                    512,
                )?,
                assignee: optional_label(&fields["assignee"], "displayName")?,
                priority: optional_label(&fields["priority"], "name")?,
            });
        }
        Ok(TicketPage {
            items,
            continuation: result.next_page_token,
        })
    }

    /// Whether the saved filter `filter` is one Jira still has.
    pub(super) async fn verify_filter(&self, filter: u64) -> Result<(), Error> {
        if !valid_id(filter) {
            return Err(Error::InvalidRequest);
        }
        let found: Value = self
            .read(&format!("rest/api/2/filter/{filter}"), &[], METADATA_LIMIT)
            .await?;
        if numeric_id(&found["id"]) != Some(filter) {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// A next page token Jira sent, or one passed back to it: `Unavailable` unless it is a
/// bounded line.
pub(super) fn validate_token(token: &str) -> Result<(), Error> {
    if !bounded_line(token, MAX_PAGE_TOKEN_BYTES) {
        return Err(Error::Unavailable);
    }
    Ok(())
}

/// Whether a page's `isLast`, when Jira sends it, agrees with whether a next page token came,
/// and no token came with an empty page.
pub(super) fn next_page_agrees(is_last: Option<bool>, next: bool, empty: bool) -> bool {
    is_last.is_none_or(|last| last != next) && !(next && empty)
}

/// The label under `key` of a person or value Jira may leave out.
pub(super) fn optional_label(value: &Value, key: &str) -> Result<Option<String>, Error> {
    if value.is_null() {
        return Ok(None);
    }
    value[key]
        .as_str()
        .ok_or(Error::Unavailable)
        .and_then(|value| safe_label(value, 512))
        .map(Some)
}

fn join_ids(ids: &[u64]) -> Result<String, Error> {
    if ids.is_empty() || ids.len() > 100 || ids.iter().any(|id| !valid_id(*id)) {
        return Err(Error::InvalidRequest);
    }
    Ok(ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
}

/// The numbers of a board's saved statuses; `InvalidRequest` when one is not written as Jira
/// writes its IDs.
fn status_numbers(ids: &[StatusId]) -> Result<Vec<u64>, Error> {
    ids.iter()
        .map(|id| number(id.as_str()).map_err(|_| Error::InvalidRequest))
        .collect()
}
