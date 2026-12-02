//! Ticket detail and its comments.

use serde::Serialize;

use crate::ids::numbers::SafeCount;
use crate::ids::provider::UpstreamIdDto;
use crate::ids::{PageCursor, TicketKey};
use crate::timestamp::Timestamp;
use crate::{Page, Success};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TicketDetail {
    pub key: TicketKey,
    pub title: String,
    pub url: String,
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
    #[schemars(range(min = 0))]
    pub estimate: Option<f64>,
    pub updated_at: Option<Timestamp>,
    pub fetched_at: Timestamp,
    pub warnings: Vec<&'static str>,
    pub comment_scope: PageCursor,
    pub comment_count: SafeCount,
    #[serde(flatten)]
    pub comments: Page<TicketComment>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TicketComments {
    pub key: TicketKey,
    pub comment_scope: PageCursor,
    pub comment_count: SafeCount,
    pub fetched_at: Timestamp,
    #[serde(flatten)]
    pub comments: Page<TicketComment>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TicketComment {
    pub id: UpstreamIdDto,
    pub url: String,
    pub author: Option<String>,
    pub author_id: Option<String>,
    pub body: String,
    /// The length of the text the issue tracker sent, before it became Markdown, in UTF-16
    /// units.
    pub original_length: u32,
    pub created_at: Timestamp,
    pub updated_at: Option<Timestamp>,
}

pub type TicketDetailResponse = Success<TicketDetail>;
pub type TicketCommentsResponse = Success<TicketComments>;
