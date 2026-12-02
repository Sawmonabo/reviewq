//! The report display index: native source spans for a published version, kept in a side
//! database beside the main one. Browser admission still uses its own validator.

use reviewq_protocol::api::reports::DisplayFallback;
use reviewq_protocol::ids::{ReceiptId, RunId};
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, TransactionBehavior, params};

pub(crate) use window::Builds;

use super::ReportSummary;
use super::versions::{read_markdown, version};
use crate::markdown::{
    DisplayIndex, DisplayLayout, DisplayWindowBlock, HtmlRendering, display_index,
    require_markdown_budget,
};
use crate::{Core, Error};

mod cards;
mod spans;
mod window;

/// Format 3 adds each finding card's leading Markdown to the layout.
pub const DISPLAY_INDEX_FORMAT: u32 = 3;
const CACHE_ENTRIES: i64 = 32;
const MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Jump by byte offset, move on either side of a returned block, or read an exact span range.
#[derive(Clone, Copy)]
pub enum DisplayWindowPosition {
    AtByte { offset: u64, with_layout: bool },
    Exact { from: u64, to: u64 },
    Before(u32),
    After(u32),
}

pub struct DisplayWindow {
    pub report: ReportSummary,
    pub state: DisplayWindowState,
}

pub enum DisplayWindowState {
    Building,
    Fallback(DisplayFallback),
    Ready {
        total_blocks: u32,
        blocks: Vec<DisplayWindowBlock>,
        previous: Option<u32>,
        next: Option<u32>,
        layout: Option<DisplayLayout>,
    },
}

/// A failed read or build of the display index: the store's own error, which the cache reads
/// to decide whether the file is damaged, or the report's refusal.
enum Failure {
    Store(reviewq_store::Error),
    Report(Error),
}

impl From<reviewq_store::Error> for Failure {
    fn from(error: reviewq_store::Error) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Report(error)
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Store(error) => error.into(),
            Failure::Report(error) => error,
        }
    }
}

impl Core {
    /// Builds the display index of a published version from its stored text, under the
    /// reader's document budget. A version over the budget is left unindexed, because the
    /// reader answers it with the `document_budget` fallback without consulting the cache.
    /// `NotFound` unless the version exists.
    pub(crate) async fn cache_report_display(
        &self,
        run: RunId,
        receipt: ReceiptId,
    ) -> Result<(), Error> {
        // Read the text on the normal reader and release its queue slot before opening or
        // writing the independent cache.
        let source = self
            .store()
            .read(move |tx| -> Result<_, Error> {
                let version = version(tx, &run, &receipt)?;
                if require_markdown_budget(&version.summary.stats).is_err() {
                    return Ok(None);
                }
                let source = read_markdown(tx, &version)?;
                Ok(Some((
                    version.artifact_id,
                    version.summary.reference.hash,
                    source,
                )))
            })
            .await?;
        let Some((artifact_id, hash, source)) = source else {
            return Ok(());
        };
        self.build_published_index(artifact_id, hash, source).await
    }
}

fn publish(
    connection: &mut Connection,
    artifact_id: &str,
    hash: &str,
    index_format: u32,
    index: DisplayIndex,
) -> Result<(), Failure> {
    let time = unix_millis().ok_or(Error::Internal)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM display_entries WHERE published_at_ms < ?1",
        [time.saturating_sub(MAX_AGE_MS)],
    )?;
    let (layout, span_count, fallback) = match index {
        DisplayIndex::Indexed(layout) => {
            let span_count = layout.blocks.len() as u32;
            (Some(layout), span_count, None)
        }
        DisplayIndex::Fallback(reason) => (None, 0, Some(fallback_label(reason))),
    };
    let (bytes, scalars, utf16) = layout.as_ref().map_or((0, 0, 0), |layout| {
        (
            layout.byte_length,
            layout.scalar_length,
            layout.utf16_length,
        )
    });
    let checksum = spans::header_checksum(hash, [span_count, bytes, scalars, utf16], fallback);
    // Make room before writing spans, while retaining the current entry on
    // an idempotent publish. A write failure rolls back the eviction as well.
    tx.execute(
        "DELETE FROM display_entries WHERE id IN (
             SELECT id FROM display_entries ORDER BY id DESC LIMIT -1 OFFSET ?1
         ) AND NOT EXISTS (
             SELECT 1 FROM display_entries WHERE artifact_id=?2 AND sha256=?3 AND index_format=?4
         )",
        params![CACHE_ENTRIES - 1, artifact_id, hash, index_format],
    )?;
    let inserted = tx.execute(
        "INSERT INTO display_entries(artifact_id,sha256,index_format,published_at_ms,span_count,byte_length,scalar_length,utf16_length,fallback,checksum)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(artifact_id,sha256,index_format) DO NOTHING",
        params![artifact_id, hash, index_format, time, span_count, bytes, scalars, utf16, fallback, checksum.as_slice()],
    )?;
    if inserted == 1
        && let Some(layout) = layout
    {
        spans::write_spans(&tx, tx.last_insert_rowid(), hash, layout.blocks)?;
    }
    tx.commit()?;
    Ok(())
}

fn fallback_label(reason: DisplayFallback) -> &'static str {
    match reason {
        DisplayFallback::DocumentBudget => "document_budget",
        DisplayFallback::ParserBudget => "parser_budget",
        DisplayFallback::DocumentContext => "document_context",
        DisplayFallback::LayoutBudget => "layout_budget",
        DisplayFallback::UnsupportedSource => "unsupported_source",
        DisplayFallback::InvalidBoundary => "invalid_boundary",
        DisplayFallback::ParserFailed => "parser_failed",
        DisplayFallback::CacheUnavailable => "cache_unavailable",
    }
}

/// keeps the windowed reader. Each finding card's card line and Location field also carry
/// their leading Markdown for the findings list. Otherwise as `build_display_index`.
pub fn build_report_display_index(source: &str) -> DisplayIndex {
    let mut index = display_index(source, HtmlRendering::Text);
    if let DisplayIndex::Indexed(layout) = &mut index {
        cards::mark(source, &mut layout.blocks);
    }
    index
}
