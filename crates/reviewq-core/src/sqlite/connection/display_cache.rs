//! Optional display metadata lives beside the authoritative database.

use reviewq_protocol::api::reports::DisplayFallback;
use reviewq_protocol::ids::{ReceiptId, RunId};
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, TransactionBehavior, params};

use crate::Error;
use crate::markdown::{DisplayIndex, require_markdown_budget};
pub(crate) use window::Builds;

use crate::Core;
use crate::sqlite::reports::{read_markdown, version};
use reviewq_store::CacheSpec;

mod layout;
mod window;

/// The display index's side file.
pub(crate) const DISPLAY_CACHE: CacheSpec = CacheSpec {
    suffix: ".findings-display",
    application_id: 0x5256_4644,
    steps: STEPS,
    page_bytes: 4096,
    // Keep the database at or below 16 MiB.
    max_pages: 4096,
};
const CACHE_ENTRIES: i64 = 32;
const MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// The display index's tables, one step.
const STEPS: &[&str] = &["
CREATE TABLE display_entries (
    id INTEGER PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256)=64),
    index_format INTEGER NOT NULL CHECK (index_format>0),
    published_at_ms INTEGER NOT NULL,
    span_count INTEGER NOT NULL CHECK (span_count BETWEEN 0 AND 512),
    byte_length INTEGER NOT NULL CHECK (byte_length BETWEEN 0 AND 1048576),
    scalar_length INTEGER NOT NULL CHECK (scalar_length BETWEEN 0 AND byte_length),
    utf16_length INTEGER NOT NULL CHECK (utf16_length BETWEEN scalar_length AND byte_length),
    fallback TEXT,
    checksum BLOB NOT NULL CHECK (length(checksum)=32),
    CHECK ((fallback IS NULL) = (span_count>0)),
    UNIQUE (artifact_id, sha256, index_format)
) STRICT;

CREATE TABLE display_spans (
    entry_id INTEGER NOT NULL REFERENCES display_entries(id) ON DELETE CASCADE,
    byte_start INTEGER NOT NULL CHECK (byte_start>=0),
    byte_end INTEGER NOT NULL CHECK (byte_end>byte_start),
    scalar_start INTEGER NOT NULL CHECK (scalar_start BETWEEN 0 AND byte_start),
    utf16_start INTEGER NOT NULL CHECK (utf16_start BETWEEN scalar_start AND byte_start),
    kind TEXT NOT NULL,
    heading_level INTEGER CHECK (heading_level BETWEEN 1 AND 6),
    lead_markdown TEXT CHECK (length(CAST(lead_markdown AS BLOB))<=1024),
    checksum BLOB NOT NULL CHECK (length(checksum)=32),
    CHECK ((kind='heading')=(heading_level IS NOT NULL)),
    PRIMARY KEY (entry_id, byte_start)
) STRICT, WITHOUT ROWID;
"];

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
    let checksum = layout::header_checksum(hash, [span_count, bytes, scalars, utf16], fallback);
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
        layout::write_spans(&tx, tx.last_insert_rowid(), hash, layout.blocks)?;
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
