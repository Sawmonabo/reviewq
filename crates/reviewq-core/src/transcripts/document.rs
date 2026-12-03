//! Display spans for one complete Markdown body of a transcript.

use std::ops::Range;

use reviewq_protocol::api::reports::{ArtifactStats, DisplayFallback};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{ReportHash, RunId, SessionKey};

use super::content::ContentReference;
use super::cursors::{Locator, parse};
use super::{State, Transcripts};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::markdown::{
    Builder, DisplayIndex, DisplayLayout, DisplayWindowBlock, HtmlRendering, MAX_INDEXED_BYTES,
    TablePage, build_display_index, require_markdown_budget,
};

pub const MAX_INDEX_BYTES: usize = 1024 * 1024;
pub const MAX_WINDOW_BYTES: u64 = 64 * 1024;
const MAX_WINDOW_BLOCKS: usize = 32;

pub struct Query {
    pub position: Position,
    pub expected: Option<ReportHash>,
}

pub enum Position {
    AtByte(u64),
    Canonical,
}

pub struct Window {
    pub hash: ReportHash,
    pub byte_length: u64,
    pub table_start: Option<u64>,
    pub bytes: Range<u64>,
    pub previous: Option<u64>,
    pub next: Option<u64>,
    pub result: WindowResult,
}

pub enum WindowResult {
    Ready(Vec<DisplayWindowBlock>),
    Table(TablePage),
    Canonical(String),
    Source {
        reason: DisplayFallback,
        canonical: bool,
        markdown: String,
    },
}

pub struct Index {
    hash: ReportHash,
    bytes: u64,
    layout: DisplayIndex,
    pages: Vec<Range<usize>>,
    source: SourcePages,
    table: Option<crate::markdown::Index>,
    canonical: bool,
}

struct Bounds {
    bytes: Range<u64>,
    previous: Option<u64>,
    next: Option<u64>,
}

#[derive(Default)]
pub struct SourcePages {
    bytes: u64,
    breaks: Vec<u64>,
    table: Option<Builder>,
}

impl SourcePages {
    pub fn for_bytes(bytes: u64) -> Self {
        Self {
            table: (MAX_INDEX_BYTES as u64 + 1..=MAX_INDEXED_BYTES)
                .contains(&bytes)
                .then(|| Builder::new(HtmlRendering::Markup)),
            ..Self::default()
        }
    }

    pub fn push(&mut self, text: &str) {
        let end = self.bytes + text.len() as u64;
        // Start each page on a UTF-8 scalar and reserve the maximum retreat
        // from the nominal boundary so the original byte cap still holds.
        while (self.breaks.len() as u64 + 1) * (MAX_WINDOW_BYTES - 3) < end {
            let offset = (self.breaks.len() as u64 + 1) * (MAX_WINDOW_BYTES - 3);
            let offset = text.floor_char_boundary((offset - self.bytes) as usize);
            self.breaks.push(self.bytes + offset as u64);
        }
        self.bytes = end;
        if let Some(table) = &mut self.table {
            table.push(text);
        }
    }

    fn page(&self, offset: u64) -> Bounds {
        if self.bytes <= MAX_WINDOW_BYTES {
            return Bounds {
                bytes: 0..self.bytes,
                previous: None,
                next: None,
            };
        }
        let page = self.breaks.partition_point(|start| *start <= offset);
        let start = |index: usize| index.checked_sub(1).map_or(0, |i| self.breaks[i]);
        let previous = page.checked_sub(1).map(start);
        let next = self.breaks.get(page).copied();
        Bounds {
            bytes: start(page)..next.unwrap_or(self.bytes),
            previous,
            next,
        }
    }
}

impl Index {
    pub fn new(hash: ReportHash, mut source: SourcePages, text: Option<&str>) -> Self {
        let bytes = source.bytes;
        let over_envelope = text.is_some_and(|text| !admitted(text));
        let mut layout = text
            .filter(|text| !text.is_empty() && !over_envelope)
            .map_or(
                DisplayIndex::Fallback(DisplayFallback::DocumentBudget),
                build_display_index,
            );
        if matches!(&layout, DisplayIndex::Indexed(layout) if layout.blocks.first().is_some_and(|block| u64::from(block.byte_end) > MAX_WINDOW_BYTES))
        {
            layout = DisplayIndex::Fallback(DisplayFallback::LayoutBudget);
        }
        let mut pages = Vec::new();
        if let DisplayIndex::Indexed(layout) = &layout {
            let mut start = 0;
            while let Some(block) = layout.blocks.get(start) {
                let start_byte = if start == 0 { 0 } else { block.byte_start };
                let ceiling = u64::from(start_byte) + MAX_WINDOW_BYTES;
                let mut end = start + 1;
                while end < layout.blocks.len()
                    && end - start < MAX_WINDOW_BLOCKS
                    && u64::from(layout.blocks[end].byte_end) <= ceiling
                {
                    end += 1;
                }
                pages.push(start..end);
                start = end;
            }
        }
        let table = source.table.take().and_then(Builder::finish).or_else(|| {
            let text = text?;
            if !over_envelope
                && !matches!(
                    &layout,
                    DisplayIndex::Fallback(
                        DisplayFallback::LayoutBudget | DisplayFallback::ParserBudget
                    )
                )
            {
                return None;
            }
            let mut table = Builder::new(HtmlRendering::Markup);
            table.push(text);
            table
                .finish()
                .filter(|index| over_envelope || index.exceeds_node_budget())
        });
        let canonical = text.is_some_and(|text| !text.is_empty() && !over_envelope)
            && table.is_none()
            && matches!(layout, DisplayIndex::Fallback(_));
        Self {
            hash,
            bytes,
            layout,
            pages,
            source,
            table,
            canonical,
        }
    }

    pub fn read(
        &self,
        query: Query,
        mut read: impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<Window, Error> {
        let Query { position, expected } = query;
        if expected
            .as_ref()
            .is_some_and(|expected| *expected != self.hash)
        {
            return Err(Error::CursorExpired);
        }
        let offset = match position {
            Position::AtByte(offset) => offset,
            Position::Canonical => {
                if !self.canonical {
                    return Err(Error::InvalidRequest);
                }
                let bytes = 0..self.bytes;
                let markdown = decode(read(bytes.clone())?)?;
                return Ok(Window {
                    hash: self.hash.clone(),
                    byte_length: self.bytes,
                    table_start: None,
                    bytes,
                    previous: None,
                    next: None,
                    result: WindowResult::Canonical(markdown),
                });
            }
        };
        if offset > self.bytes {
            return Err(Error::InvalidRequest);
        }
        let (bounds, result) = match &self.layout {
            DisplayIndex::Indexed(layout) if !self.pages.is_empty() => {
                self.read_page(layout, offset, &mut read)?
            }
            DisplayIndex::Fallback(reason) => self.read_source(offset, *reason, &mut read)?,
            DisplayIndex::Indexed(_) => return Err(Error::Unavailable),
        };
        Ok(Window {
            hash: self.hash.clone(),
            byte_length: self.bytes,
            table_start: self.table.as_ref().map(|table| table.start),
            bytes: bounds.bytes,
            previous: bounds.previous,
            next: bounds.next,
            result,
        })
    }

    fn read_source(
        &self,
        offset: u64,
        reason: DisplayFallback,
        read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<(Bounds, WindowResult), Error> {
        let mut bounds = self.source.page(offset);
        if let Some(table) = &self.table {
            let in_table = table.start <= offset && offset < table.end
                || (offset == self.bytes && table.end == self.bytes);
            if in_table {
                let group = table.group(offset);
                let previous = group.previous.or_else(|| {
                    table
                        .start
                        .checked_sub(1)
                        .map(|before| self.source.page(before).bytes.start)
                });
                let next = group
                    .next
                    .or_else(|| (table.end < self.bytes).then_some(table.end));
                let markdown = decode(read(group.bytes.clone())?)?;
                let result = WindowResult::Table(table.page(&group, markdown));
                return Ok((
                    Bounds {
                        bytes: group.bytes,
                        previous,
                        next,
                    },
                    result,
                ));
            }
            if offset < table.start && bounds.bytes.end > table.start {
                bounds.bytes.end = table.start;
                bounds.next = Some(table.start);
            }
            if offset >= table.end {
                if bounds.bytes.start <= table.end {
                    bounds.bytes.start = table.end;
                    bounds.previous = Some(table.group(table.end).bytes.start);
                } else if bounds.previous.is_some_and(|previous| previous < table.end) {
                    bounds.previous = Some(table.end);
                }
            }
        }
        let markdown = decode(read(bounds.bytes.clone())?)?;
        Ok((
            bounds,
            WindowResult::Source {
                reason,
                markdown,
                canonical: self.canonical,
            },
        ))
    }

    fn read_page(
        &self,
        layout: &DisplayLayout,
        offset: u64,
        read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<(Bounds, WindowResult), Error> {
        let page = self
            .pages
            .partition_point(|range| u64::from(layout.blocks[range.end - 1].byte_end) <= offset)
            .min(self.pages.len() - 1);
        let indices = self.pages[page].clone();
        let start = |page: usize| {
            if page == 0 {
                0
            } else {
                u64::from(layout.blocks[self.pages[page].start].byte_start)
            }
        };
        let bytes = start(page)..u64::from(layout.blocks[indices.end - 1].byte_end);
        let piece = decode(read(bytes.clone())?)?;
        let mut blocks = Vec::with_capacity(indices.len());
        for span in &layout.blocks[indices] {
            let from = (u64::from(span.byte_start) - bytes.start) as usize;
            let to = (u64::from(span.byte_end) - bytes.start) as usize;
            let markdown = piece.get(from..to).ok_or(Error::CursorExpired)?.to_owned();
            blocks.push(DisplayWindowBlock {
                span: span.clone(),
                markdown,
            });
        }
        // The first block owns the leading blank source, including its coordinates.
        if page == 0
            && let Some(first) = blocks.first_mut()
            && first.span.byte_start != 0
        {
            first.markdown = piece[..first.span.byte_end as usize].to_owned();
            first.span.byte_start = 0;
            first.span.scalar_start = 0;
            first.span.utf16_start = 0;
        }
        let previous = page.checked_sub(1).map(start);
        let next = (page + 1 < self.pages.len()).then(|| start(page + 1));
        Ok((
            Bounds {
                bytes,
                previous,
                next,
            },
            WindowResult::Ready(blocks),
        ))
    }
}

/// A document window read through a sealed content reference, with the item and generation
/// the reference names.
pub struct WindowRead {
    pub item: String,
    pub generation: String,
    pub window: Snapshot<Window>,
}

impl Transcripts<'_> {
    /// A window of the document a sealed content reference names, from `byte_offset`, which a
    /// read past the start proves with the document's `sha256`.
    pub async fn document_window(
        &self,
        state: &State,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        reference: &str,
        (byte_offset, sha256): (Option<u64>, Option<&str>),
    ) -> Result<WindowRead, Error> {
        let reference = Locator::decode(self.core, reference, &run, &session)?;
        let offset = byte_offset.unwrap_or(0);
        if offset != 0 && sha256.is_none() {
            return Err(Error::CursorExpired);
        }
        let window = self
            .read_document(
                state,
                actor,
                (run, session),
                &reference,
                Query {
                    position: Position::AtByte(offset),
                    expected: sha256.map(parse).transpose()?,
                },
            )
            .await?;
        Ok(WindowRead {
            item: reference.item,
            generation: reference.generation,
            window,
        })
    }

    /// The whole canonical Markdown of the document a sealed content reference names, with
    /// its hash, when the document still has `sha256`.
    pub async fn document_markdown(
        &self,
        state: &State,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        reference: &str,
        sha256: &str,
    ) -> Result<(String, ReportHash), Error> {
        let reference = Locator::decode(self.core, reference, &run, &session)?;
        let window = self
            .read_document(
                state,
                actor,
                (run, session),
                &reference,
                Query {
                    position: Position::Canonical,
                    expected: Some(parse(sha256)?),
                },
            )
            .await?
            .value;
        let WindowResult::Canonical(markdown) = window.result else {
            return Err(Error::Internal);
        };
        Ok((markdown, window.hash))
    }

    /// The source of the drawing block that starts at `offset` in the document a sealed
    /// content reference names.
    pub async fn drawing_source(
        &self,
        state: &State,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        token: &str,
        offset: u64,
        expected: ReportHash,
    ) -> Result<String, Error> {
        let reference = Locator::decode(self.core, token, &run, &session)?;
        let window = self
            .read_document(
                state,
                actor,
                (run, session),
                &reference,
                Query {
                    position: Position::AtByte(offset),
                    expected: Some(expected),
                },
            )
            .await?;
        match window.value.result {
            WindowResult::Ready(blocks) => blocks
                .into_iter()
                .find(|block| u64::from(block.span.byte_start) == offset)
                .map(|block| block.markdown)
                .ok_or(Error::CursorExpired),
            WindowResult::Source { markdown, .. }
                if offset == 0 && window.value.bytes == (0..window.value.byte_length) =>
            {
                Ok(markdown)
            }
            _ => Err(Error::CursorExpired),
        }
    }

    async fn read_document(
        &self,
        state: &State,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        reference: &Locator,
        query: Query,
    ) -> Result<Snapshot<Window>, Error> {
        let selected = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let value = match reference.source()? {
            ContentReference::File(reference) => {
                state
                    .files
                    .document(selected.value.clone(), reference, query)
                    .await?
            }
            ContentReference::Live(reference) => {
                state
                    .live
                    .as_ref()
                    .ok_or(Error::Unavailable)?
                    .document(selected.value.clone(), reference, query)
                    .await?
            }
        };
        if self.session(actor, run, session).await?.value != selected.value {
            return Err(Error::CursorExpired);
        }
        Ok(Snapshot {
            value,
            cursor: selected.cursor,
        })
    }
}

fn admitted(text: &str) -> bool {
    let mut lines = 0;
    let mut maximum = 0;
    for line in text.split_terminator('\n') {
        lines += 1;
        maximum = maximum.max(line.strip_suffix('\r').unwrap_or(line).len());
    }
    // A count past the largest exact JSON integer is far over the budget.
    let stats = || {
        Some(ArtifactStats {
            byte_length: SafeCount::new(text.len() as u64)?,
            total_code_points: SafeCount::new(0)?,
            line_count: SafeCount::new(lines)?,
            max_line_bytes: SafeCount::new(maximum as u64)?,
        })
    };
    stats().is_some_and(|stats| require_markdown_budget(&stats).is_ok())
}

fn decode(bytes: Vec<u8>) -> Result<String, Error> {
    String::from_utf8(bytes).map_err(|_| Error::CursorExpired)
}
