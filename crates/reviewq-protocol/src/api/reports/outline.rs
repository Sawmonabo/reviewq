//! A report past the reader's limits, read through the report scan route: the outline the
//! reader groups, and one group's text.

use serde::Serialize;

use crate::api::markdown::{MarkdownDefinition, MarkdownWindow};
use crate::api::reports::DisplayBlockKind;
use crate::ids::ReportHash;
use crate::ids::numbers::SafeCount;
use crate::reply::Success;

/// One row of a report's outline: a heading, a card line or Location field, a table, or a run
/// of other blocks. Its window gives its starts, end, context lines, edges and labels, without
/// its text.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportOutlineRow {
    pub window: MarkdownWindow,
    pub kind: DisplayBlockKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<SafeCount>,
    /// A heading of level 1 to 3 as written, when it fits the outline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_markdown: Option<String>,
    /// A finding card's card line, or its Location field through its first location.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_markdown: Option<String>,
}

/// The rows of a report's outline after the asked row.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportOutline {
    pub sha256: ReportHash,
    pub byte_length: SafeCount,
    pub rows: Vec<ReportOutlineRow>,
    /// The row the next reply starts at, when the outline goes on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_row: Option<SafeCount>,
    /// The report's link definitions, on the first reply.
    pub definitions: Vec<MarkdownDefinition>,
}

/// The bytes of a report from one byte to another, as Markdown.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportScanText {
    pub sha256: ReportHash,
    pub markdown: String,
}

pub type ReportOutlineResponse = Success<ReportOutline>;
pub type ReportScanTextResponse = Success<ReportScanText>;
