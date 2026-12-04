//! Markdown to on-screen text, display blocks for the browser's reader, and tables the reader
//! can page.

use std::future::Future;
use std::sync::Arc;

use reviewq_protocol::api::reports::ArtifactStats;
use reviewq_protocol::api::reports::table::PreparedTable;
use reviewq_protocol::ids::ReportHash;

pub(crate) use display::display_index;
pub use display::{
    DisplayBlock, DisplayBlockKind, DisplayIndex, DisplayLayout, DisplayWindowBlock, HtmlRendering,
    MAX_DISPLAY_BLOCKS, MAX_DISPLAY_CARD_LEADS_BYTES, MAX_DISPLAY_HEADING_BYTES,
    MAX_DISPLAY_HEADINGS_BYTES, MAX_WINDOW_JSON_BYTES, attach, build_display_index,
    json_text_bytes, project_block, project_layout, remove_tables,
};
pub use mermaid::{DRAWING_RECIPE, drawing_digest, mermaid_sources};
pub(crate) use mermaid::{
    Undrawable, diagram_source, is_mermaid, js_space, reads_as_mermaid_fence, undrawable,
};
pub(crate) use paged_table::Builder;
pub use paged_table::{
    ContextRange, Index, MAX_INDEXED_BYTES, RangeInfo, TablePage, project_table,
};
pub use parse::code_ranges;
pub(crate) use parse::{Parse, REPORT_MARKDOWN, fenced_code, shift_headings};
pub use scan::{
    AllowedCut, AllowedKind, Cutting, Displayed, Reading, Run, Scan, ShownWindow, WINDOW_BYTES,
    WindowFind, WindowHit, allowed_cuts, cut_posted,
};
pub(crate) use table_cache::State;
pub(crate) use text::displayed_document;
pub use text::{MAX_DISCUSSION_TEXT_SOURCE_BYTES, discussion_text, displayed_markdown};

use crate::{Core, Error};

mod display;
mod html;
mod mermaid;
mod paged_table;
mod parse;
mod scan;
mod table;
mod table_cache;
mod text;

/// Longest line of a Markdown text the readers take, in bytes.
const MAX_MARKDOWN_LINE_BYTES: usize = 16 * 1024;
/// Largest Markdown text the readers take, in bytes.
const MAX_MARKDOWN_BYTES: u64 = 1024 * 1024;
/// Most lines of a Markdown text the readers take.
const MAX_MARKDOWN_LINES: u64 = 10_000;
/// Most nodes a parsed Markdown text may make, in this service and in the browser.
const MAX_PARSE_NODES: usize = 60_000;
/// What the page shows for an image with no alt text: `imageLabel` in
/// `web/src/components/markdown/parse-markdown.ts`.
pub(crate) const IMAGE_FALLBACK: &str = "Attachment";

/// Markdown reads that keep memory between calls: the prepared tables and the indexed long
/// table.
pub struct Markdown<'a> {
    pub(crate) core: &'a Core,
}

impl Markdown<'_> {
    /// One table of a verified, individually bounded Markdown block, for the table reader.
    pub async fn table(&self, source: &str) -> Option<PreparedTable> {
        self.core.0.markdown.table(source).await
    }

    /// The first table of a report version that the table reader can show, at its place in
    /// the whole text.
    pub async fn document_table(&self, source: &str) -> Option<PreparedTable> {
        self.core.0.markdown.document_table(source).await
    }

    /// The row groups of the one long table of a report version, read chunk by chunk with
    /// `read_chunk`. The caller has authorized these immutable report bytes and rechecks the
    /// receipt while resolving each chunk. The retained index holds only spans.
    pub async fn table_pages<F>(
        &self,
        hash: ReportHash,
        bytes: u64,
        read_chunk: impl FnMut(u64) -> F + Send,
    ) -> Result<Option<Arc<Index>>, Error>
    where
        F: Future<Output = Result<Option<Vec<u8>>, Error>> + Send,
    {
        self.core
            .0
            .markdown
            .table_pages(hash, bytes, read_chunk)
            .await
    }
}

/// Refuses a Markdown text over 1 MiB, over 10,000 lines or with a line over
/// `MAX_MARKDOWN_LINE_BYTES`, from its counts.
pub(crate) fn require_markdown_budget(stats: &ArtifactStats) -> Result<(), Error> {
    if stats.byte_length.get() > MAX_MARKDOWN_BYTES
        || stats.line_count.get() > MAX_MARKDOWN_LINES
        || stats.max_line_bytes.get() > MAX_MARKDOWN_LINE_BYTES as u64
    {
        return Err(Error::PayloadTooLarge);
    }
    Ok(())
}
