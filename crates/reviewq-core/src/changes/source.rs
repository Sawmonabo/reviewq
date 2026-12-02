//! A window of one patch's source rows, found by row, byte, line or end through the patch's
//! checkpoint index, and the source route.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::changes::PatchSide;
use reviewq_protocol::api::changes::source as dto;
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{FileId, GitSha, PatchETag, ReviewId};
use serde::Deserialize;

pub(super) use index::{CHECKPOINT_BYTES, IndexBuilder, SourceIndex};
pub(super) use window::is_continuation;

use super::revision::PatchRevision;
use super::{Changes, check_source, parse_review, patch_revision, read_source, valid_revision};
use crate::Error;
use crate::actor::Actor;
use crate::settings::RuntimeSources;

mod index;
mod window;

pub(super) const PATCH_SOURCE_ROWS: usize = 128;
pub(super) const PATCH_SOURCE_BYTES: usize = 128 * 1024;
// Include the preceding checkpoint plus the maximum UTF-8 boundary lookbehind.
pub(super) const SEEK_BEHIND_BYTES: usize = CHECKPOINT_BYTES + 4;

/// The query of the source route: the patch, and one way to find the window.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceQuery {
    revision: String,
    file_id: String,
    row: Option<usize>,
    byte: Option<usize>,
    side: Option<Side>,
    line: Option<u32>,
    before: Option<usize>,
    last: Option<u8>,
}

impl SourceQuery {
    fn target(&self) -> Result<PatchSourceTarget, Error> {
        match (
            self.row,
            self.byte,
            &self.side,
            self.line,
            self.before,
            self.last,
        ) {
            (Some(row), byte, None, None, None, None) => Ok(PatchSourceTarget::Row { row, byte }),
            (None, Some(byte), None, None, None, None) => Ok(PatchSourceTarget::Byte(byte)),
            (None, None, Some(side), Some(line), None, None) if line > 0 => {
                let side = match side {
                    Side::Old => PatchSide::Old,
                    Side::New => PatchSide::New,
                };
                Ok(PatchSourceTarget::Line { side, line })
            }
            (None, None, None, None, Some(before), None) => Ok(PatchSourceTarget::Before(before)),
            (None, None, None, None, None, Some(1)) => Ok(PatchSourceTarget::End),
            _ => Err(Error::InvalidRequest),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Old,
    New,
}

pub(super) struct PatchSourceRequest {
    pub revision: String,
    pub file_id: String,
    pub etag: String,
    pub target: PatchSourceTarget,
}

#[derive(Clone, Copy)]
pub enum PatchSourceTarget {
    Row { row: usize, byte: Option<usize> },
    Byte(usize),
    Line { side: PatchSide, line: u32 },
    Before(usize),
    End,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PatchSourceCursor {
    /// Zero-based physical row.
    pub row: usize,
    /// Absolute UTF-8 byte offset in the original patch.
    pub byte: usize,
}

pub(super) struct PatchSourcePage {
    pub revision: PatchRevision,
    pub file_id: String,
    pub etag: String,
    pub window: PatchSourceWindow,
}

pub struct PatchSourceWindow {
    pub total: PatchSourceCursor,
    pub rows: Vec<PatchSourceRow>,
    pub next: Option<PatchSourceCursor>,
}

pub struct PatchSourceRow {
    pub row: usize,
    /// Source byte of the hunk header, when the row belongs to a hunk.
    pub hunk: Option<usize>,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub row_start: usize,
    pub row_end: usize,
    pub source_start: usize,
    pub source_end: usize,
    pub text: String,
}

pub(super) trait SourceRead: Send {
    fn read(&mut self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>>;
}

impl Changes<'_> {
    /// One window of a patch's source rows as the JSON reply, at most `PATCH_SOURCE_BYTES`,
    /// with the patch's ETag. `if_match` is the one ETag the caller sent.
    pub async fn patch_source(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: SourceQuery,
        if_match: Option<PatchETag>,
    ) -> Result<(Vec<u8>, String), Error> {
        let review_id = parse_review(review)?;
        if !valid_revision(&query.revision) || FileId::new(query.file_id.as_str()).is_err() {
            return Err(Error::InvalidRequest);
        }
        let target = query.target()?;
        let if_match = if_match.ok_or(Error::PreconditionFailed)?;
        let selected = read_source(self.core, sources, &actor, &review_id).await?;
        let page = selected
            .state()?
            .read_source_window(
                selected.value.identity.clone(),
                PatchSourceRequest {
                    revision: query.revision,
                    file_id: query.file_id,
                    etag: if_match.as_str().to_owned(),
                    target,
                },
            )
            .await?;
        check_source(self.core, sources, &actor, &review_id, &selected).await?;
        let response = dto::PatchSourceResponse {
            cursor: selected.cursor,
            data: dto::PatchSourcePage {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&page.revision.id)?,
                file_id: FileId::new(&page.file_id).map_err(|_| Error::Internal)?,
                base_sha: GitSha::new(&page.revision.base.to_string())
                    .map_err(|_| Error::Internal)?,
                start_sha: GitSha::new(&page.revision.start.to_string())
                    .map_err(|_| Error::Internal)?,
                head_sha: GitSha::new(&page.revision.head.to_string())
                    .map_err(|_| Error::Internal)?,
                patch_etag: PatchETag::new(page.etag.as_str()).map_err(|_| Error::Internal)?,
                total_bytes: SafeCount::new(page.window.total.byte as u64)
                    .ok_or(Error::Internal)?,
                total_rows: SafeCount::new(page.window.total.row as u64).ok_or(Error::Internal)?,
                rows: page
                    .window
                    .rows
                    .into_iter()
                    .map(source_row)
                    .collect::<Result<_, _>>()?,
                next: page
                    .window
                    .next
                    .map(|next| {
                        Ok::<_, Error>(dto::PatchSourceCursor {
                            row: SafeCount::new(next.row as u64).ok_or(Error::Internal)?,
                            byte: SafeCount::new(next.byte as u64).ok_or(Error::Internal)?,
                        })
                    })
                    .transpose()?,
            },
        };
        let bytes = serde_json::to_vec(&response).map_err(|_| Error::Internal)?;
        if bytes.len() > PATCH_SOURCE_BYTES {
            return Err(Error::Internal);
        }
        Ok((bytes, page.etag))
    }
}

fn source_row(row: PatchSourceRow) -> Result<dto::PatchSourceRow, Error> {
    Ok(dto::PatchSourceRow {
        row: SafeCount::new(row.row as u64).ok_or(Error::Internal)?,
        hunk: row
            .hunk
            .map(|value| SafeCount::new(value as u64).ok_or(Error::Internal))
            .transpose()?,
        old_line: row
            .old_line
            .map(|value| SafeCount::new(u64::from(value)).ok_or(Error::Internal))
            .transpose()?,
        new_line: row
            .new_line
            .map(|value| SafeCount::new(u64::from(value)).ok_or(Error::Internal))
            .transpose()?,
        row_start: SafeCount::new(row.row_start as u64).ok_or(Error::Internal)?,
        row_end: SafeCount::new(row.row_end as u64).ok_or(Error::Internal)?,
        source_start: SafeCount::new(row.source_start as u64).ok_or(Error::Internal)?,
        source_end: SafeCount::new(row.source_end as u64).ok_or(Error::Internal)?,
        text: row.text,
    })
}
