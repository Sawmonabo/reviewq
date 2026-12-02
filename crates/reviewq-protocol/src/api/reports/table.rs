use crate::api::reports::TableColumn;
use crate::ids::ReportHash;
use crate::ids::ResourceId;
use crate::ids::numbers::SafeCount;
use crate::reply::Success;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct PreparedTable {
    /// Half-open UTF-16 positions within the accompanying verified Markdown.
    pub start: u32,
    pub end: u32,
    #[schemars(length(min = 1, max = 16))]
    pub columns: Vec<TableColumn>,
    #[schemars(length(min = 2, max = 129))]
    pub rows: Vec<Vec<Vec<TableInline>>>,
    pub encoded_bytes: u32,
    pub nodes: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum TableInline {
    Text { start: u32, end: u32 },
    Code { start: u32, end: u32, text: String },
    Emphasis,
    Strong,
    Strike,
    Link { href: String, title: String },
    Close,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TablePage {
    pub header: String,
    pub header_in_source: bool,
    #[schemars(length(min = 1, max = 16))]
    pub widths: Vec<u8>,
    pub first_row: SafeCount,
    pub row_count: SafeCount,
    pub total_rows: SafeCount,
    pub markdown: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportTableRange {
    pub byte_start: SafeCount,
    pub byte_end: SafeCount,
    pub scalar_start: SafeCount,
    pub previous_byte: Option<SafeCount>,
    pub next_byte: Option<SafeCount>,
    pub content: ReportTableContent,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum ReportTableContent {
    Table { page: TablePage },
    Markdown { markdown: String },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ReportTable {
    pub receipt_id: ResourceId,
    pub sha256: ReportHash,
    pub table_start: Option<SafeCount>,
    pub table_end: Option<SafeCount>,
    pub range: Option<ReportTableRange>,
}

pub type ReportTableResponse = Success<ReportTable>;
