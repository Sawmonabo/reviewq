//! Jira as an open issue tracker connection: the reads the queue and the ticket view make
//! through the connection.

use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{
    BoardScope, CommentOrder, IssueTrackerConnection, SprintPage, TicketCommentPage,
    TicketIdentity, TicketOpening, TicketPage,
};
use reviewq_core::providers::paging::Position;
use reviewq_core::providers::shown_label;
use reviewq_core::queue::ArchiveMembership;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::{BoardId, IssueId, SprintId};
use serde_json::Value;

use super::boards::numeric_id;
use super::client::{Jira, METADATA_LIMIT, number, valid_id};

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
        position: Option<Position>,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketCommentPage, Error>> {
        Box::pin(self.authorized_comments(key, expected_issue, position, limit, order))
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
        position: Option<Position>,
        include_closed: bool,
    ) -> BoxFuture<'_, Result<SprintPage, Error>> {
        Box::pin(async move {
            self.sprint_page(number(board.as_str())?, position, include_closed)
                .await
        })
    }

    fn issues(
        &self,
        board: BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<Position>,
        limit: u16,
    ) -> BoxFuture<'_, Result<TicketPage, Error>> {
        Box::pin(async move { self.issue_page(&board, sprint, continuation, limit).await })
    }

    fn sprint_tickets(
        &self,
        board: BoardScope,
        sprint: SprintId,
        continuation: Option<Position>,
    ) -> BoxFuture<'_, Result<TicketPage, Error>> {
        Box::pin(async move { self.sprint_ticket_page(&board, sprint, continuation).await })
    }

    fn rate_pause(&self) -> Duration {
        self.http.paused_for(&self.api)
    }
}

impl Jira {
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

/// The label under `key` of a person or value Jira may leave out, cut as a list row's label
/// is; `None` when it is missing or blank.
pub(super) fn optional_label(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .map(|text| shown_label(text, 512, ""))
        .filter(|text| !text.is_empty())
}
