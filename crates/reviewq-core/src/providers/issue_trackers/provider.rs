//! The issue tracker contract: the provider, built once per kind, and the connection it opens
//! for a saved connection, with what their reads return.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::{BoardId, CommentId, IssueId, SprintId, StatusId};
use url::Url;

use super::descriptor::IssueTrackerDescriptor;
use crate::Result;
use crate::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use crate::providers::paging::Position;
use crate::queue::ArchiveMembership;
use crate::settings::ConnectionLease;
use crate::settings::workspace::{BoardSelectionDraft, WorkspaceDraft};

/// An issue tracker provider, built once at start-up from its services. It holds no
/// connection.
pub trait IssueTrackerProvider: Send + Sync {
    fn descriptor(&self) -> &'static IssueTrackerDescriptor;

    /// Cleans up entered values before a token is chosen.
    fn normalize(&self, draft: Connection) -> Result<Connection>;

    /// Tests a connection.
    fn verify(&self, authority: ConnectionAuthority) -> BoxFuture<'_, Result<VerifiedAccount>>;

    /// Boards, one board, statuses, filters and sprints.
    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage>>;

    /// Whether every project key and the estimate field of a board draft are this tracker's.
    /// No network.
    fn valid_board_fields(&self, board: &BoardSelectionDraft) -> bool;

    /// The issue tracker half of checking a workspace: each board in draft order, with
    /// `enabled_rule` called for an enabled board right before its first issue page.
    fn verify_boards<'a>(
        &'a self,
        connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        enabled_rule: &'a (dyn Fn(&BoardScope) -> Result<()> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedBoards>>;

    /// The text this provider writes for `text` as an ID of `kind`, or `None` when it is not
    /// one. No network.
    fn canonical_id(&self, kind: IssueTrackerIdKind, text: &str) -> Option<String>;

    /// Opens a connection.
    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>>;

    /// Whether `text` is a key the tracker could issue.
    fn is_key(&self, text: &str) -> bool;

    /// The web link to ticket `key` under `site`, parsed once by
    /// [`crate::providers::link_base`].
    fn ticket_link(&self, site: &Url, key: &TicketKey) -> Url;
}

/// A board-filtered issue with provider-verified fields.
#[derive(Debug)]
pub struct ScopedTicket {
    pub key: TicketKey,
    pub title: String,
    pub project: String,
    pub status_id: StatusId,
    pub status: String,
    pub assignee: Option<String>,
    pub priority: Option<String>,
    pub estimate: Option<f64>,
    pub estimate_warning: Option<String>,
}

pub struct TicketPage {
    pub items: Vec<ScopedTicket>,
    /// Where the page after it starts; `None` where the tracker says the list ends.
    pub continuation: Option<Position>,
}

/// One saved connection to an issue tracker, open.
pub trait IssueTrackerConnection: Send + Sync {
    fn archive_memberships(
        &self,
        board: BoardScope,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<Vec<(TicketKey, ArchiveMembership)>>>;
    fn issue_identity(&self, key: TicketKey) -> BoxFuture<'_, Result<Option<TicketIdentity>>>;
    fn issue_detail(
        &self,
        key: TicketKey,
        estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketOpening>>;
    fn issue_comments(
        &self,
        key: TicketKey,
        expected_issue: IssueId,
        position: Option<Position>,
        limit: u16,
        order: CommentOrder,
    ) -> BoxFuture<'_, Result<TicketCommentPage>>;
    fn invalidate_issue_details(&self, key: Option<&TicketKey>);
    fn sprints(
        &self,
        board: BoardId,
        position: Option<Position>,
        include_closed: bool,
    ) -> BoxFuture<'_, Result<SprintPage>>;
    fn issues(
        &self,
        board: BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<Position>,
        limit: u16,
    ) -> BoxFuture<'_, Result<TicketPage>>;
    /// One page of the tickets `sprint` of `board` holds in the board's scope, in every status,
    /// from `continuation`.
    fn sprint_tickets(
        &self,
        board: BoardScope,
        sprint: SprintId,
        continuation: Option<Position>,
    ) -> BoxFuture<'_, Result<TicketPage>>;

    /// How long the tracker's rate limit still asks ReviewQ to wait, or zero.
    fn rate_pause(&self) -> Duration;
}

/// A board of the workspace as the tracker verified it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoardScope {
    pub selection: BoardSelectionDraft,
    pub label: String,
    pub board_type: BoardType,
}

/// The boards of a workspace draft, each checked on the tracker.
pub struct VerifiedBoards {
    pub boards: Vec<BoardScope>,
}

pub struct ScopedSprint {
    pub board: BoardId,
    pub id: SprintId,
    pub label: String,
    pub active: bool,
}

pub struct SprintPage {
    pub items: Vec<ScopedSprint>,
    /// Where the page after it starts; `None` where the tracker says the list ends.
    pub next: Option<Position>,
}

#[derive(Clone)]
pub struct TicketIdentity {
    pub key: TicketKey,
    pub title: String,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum CommentOrder {
    Newest,
    Oldest,
}

#[derive(Clone)]
pub struct TicketOpening {
    pub detail: TicketDetail,
    pub comments: TicketCommentPage,
}

#[derive(Clone)]
pub struct TicketDetail {
    pub identity: TicketIdentity,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub assignee: Option<String>,
    pub assignee_id: Option<String>,
    pub reporter: Option<String>,
    pub reporter_id: Option<String>,
    pub issue_type: Option<String>,
    pub labels: Vec<String>,
    pub components: Vec<String>,
    pub description: Option<String>,
    pub estimate: Option<f64>,
    pub updated_at_ms: Option<i64>,
    pub warning: Option<&'static str>,
}

#[derive(Clone)]
pub struct TicketCommentPage {
    pub issue: IssueId,
    pub url: String,
    pub fetched_at_ms: i64,
    pub items: Vec<TicketComment>,
    pub total: u32,
    /// Where the next comments start, after the last one this page holds; `None` when no
    /// comment follows it.
    pub next: Option<Position>,
}

#[derive(Clone)]
pub struct TicketComment {
    pub id: CommentId,
    pub author: Option<String>,
    pub author_id: Option<String>,
    /// The comment's web link.
    pub url: String,
    pub created_at_ms: i64,
    pub updated_at_ms: Option<i64>,
    /// The comment as Markdown.
    pub body: String,
    /// The length of the text the tracker sent, before any conversion, in UTF-16 units.
    pub original_length: u32,
}

/// The kinds of ID an issue tracker provider owns and checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssueTrackerIdKind {
    Board,
    Sprint,
    Status,
    Filter,
    Issue,
    Comment,
}
