//! The report scan route's reads, for a report past the reader's limits: its outline, cut again
//! from its start on each ask, and one group's bytes. Nothing is kept between asks.

use std::ops::Range;

use reviewq_protocol::api::markdown::{
    MarkdownContainer, MarkdownDefinition, MarkdownDefinitionUse, MarkdownFootnote,
    MarkdownNextLine, MarkdownWindow,
};
use reviewq_protocol::api::reports::outline::{ReportOutline, ReportOutlineRow, ReportScanText};
use reviewq_protocol::api::reports::{DisplayBlockKind as RowKind, ReportReference};
use reviewq_protocol::ids::RunId;
use satteri_pulldown_cmark::{Event, Parser, Tag};

use super::Reports;
use super::artifacts::read_artifact_bytes;
use super::display_index::cards;
use super::versions::{authorized_version, count};
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::markdown::{
    Cutting, DisplayBlock, DisplayBlockKind, MAX_DISPLAY_HEADING_BYTES, MAX_WINDOW_JSON_BYTES,
    REPORT_MARKDOWN, json_text_bytes,
};

/// The bytes one store job reads.
const PIECE_BYTES: u64 = 64 * 1024;
/// The most rows an outline splits at its headings, cards and tables; past it each window is
/// one row.
const MAX_ROWS: usize = 16_384;
/// The most heading and card text an outline carries.
const MAX_OUTLINE_TEXT_BYTES: usize = 256 * 1024;
/// The most bytes one text ask reads: a finding's group of 512 KiB and the next group's first
/// line, inside one answer.
const MAX_TEXT_BYTES: u64 = 576 * 1024;

/// What an outline has given so far, against its bounds.
#[derive(Default)]
struct Outline {
    rows: Vec<ReportOutlineRow>,
    text_bytes: usize,
}

impl Reports<'_> {
    /// The outline rows of a version's text after row `after`, as many as one answer holds,
    /// and on the first answer the text's definitions. Each ask reads and cuts the whole text
    /// again from its start, on a blocking thread.
    pub async fn scan_outline(
        self,
        actor: Actor,
        run: RunId,
        reference: ReportReference,
        after: u64,
    ) -> Result<Snapshot<ReportOutline>, Error> {
        let after = usize::try_from(after).map_err(|_| Error::InvalidRequest)?;
        let mut state = Reading {
            cutting: Cutting::new(),
            outline: Outline::default(),
            carry: Vec::new(),
        };
        let mut at = 0;
        let (length, definitions, cursor) = loop {
            let read = self
                .read_bytes(
                    actor.clone(),
                    run.clone(),
                    reference.clone(),
                    at..at + PIECE_BYTES,
                )
                .await?;
            let (length, bytes) = read.value;
            if bytes.is_empty() && at < length {
                return Err(Error::Internal);
            }
            at += bytes.len() as u64;
            let last = at >= length;
            let (back, definitions) = tokio::task::spawn_blocking(move || {
                let definitions = state.cut(&bytes, last);
                (state, definitions)
            })
            .await
            .map_err(|_| Error::Unavailable)?;
            state = back;
            if let Some(definitions) = definitions? {
                break (length, definitions, read.cursor);
            }
        };
        let mut rows = state
            .outline
            .rows
            .split_off(after.min(state.outline.rows.len()));
        for row in &mut rows {
            for definition in &mut row.window.definitions {
                definition.referenced = state.cutting.referenced(&definition.label);
            }
        }
        let mut next_row = None;
        while rows.len() > 1 && reply_bytes(&rows) > MAX_WINDOW_JSON_BYTES {
            rows.pop();
            next_row = Some(count((after + rows.len()) as u64)?);
        }
        Ok(Snapshot {
            value: ReportOutline {
                sha256: reference.sha256,
                byte_length: count(length)?,
                rows,
                next_row,
                definitions: if after == 0 { definitions } else { Vec::new() },
            },
            cursor,
        })
    }

    /// The bytes `bytes` of a version's text as Markdown, which must start and end on a
    /// character.
    pub async fn scan_text(
        self,
        actor: Actor,
        run: RunId,
        reference: ReportReference,
        bytes: Range<u64>,
    ) -> Result<Snapshot<ReportScanText>, Error> {
        if bytes.start >= bytes.end || bytes.end - bytes.start > MAX_TEXT_BYTES {
            return Err(Error::InvalidRequest);
        }
        let mut markdown = Vec::new();
        let mut at = bytes.start;
        let mut cursor = None;
        while at < bytes.end {
            let read = self
                .read_bytes(
                    actor.clone(),
                    run.clone(),
                    reference.clone(),
                    at..(at + PIECE_BYTES).min(bytes.end),
                )
                .await?;
            let (length, part) = read.value;
            if bytes.end > length || part.is_empty() {
                return Err(Error::InvalidRequest);
            }
            at += part.len() as u64;
            markdown.extend_from_slice(&part);
            cursor = Some(read.cursor);
        }
        Ok(Snapshot {
            value: ReportScanText {
                sha256: reference.sha256,
                markdown: String::from_utf8(markdown).map_err(|_| Error::InvalidRequest)?,
            },
            cursor: cursor.ok_or(Error::Internal)?,
        })
    }

    /// The text's length and its bytes `bytes`, cut at its end, in one store job that checks
    /// the actor's reach again.
    async fn read_bytes(
        self,
        actor: Actor,
        run: RunId,
        reference: ReportReference,
        bytes: Range<u64>,
    ) -> Result<Snapshot<(u64, Vec<u8>)>, Error> {
        self.core
            .store()
            .read(move |tx| {
                let version = authorized_version(tx, &actor, &run, &reference)?;
                let length = version.summary.stats.byte_length.get();
                let end = bytes.end.min(length);
                let part = if bytes.start < end {
                    read_artifact_bytes(tx, &version.artifact_id, bytes.start, end)?.bytes
                } else {
                    Vec::new()
                };
                snapshot(tx, (length, part))
            })
            .await
    }
}

/// An outline being cut: the cut, its rows, and the bytes of a character the last piece read
/// did not finish.
struct Reading {
    cutting: Cutting,
    outline: Outline,
    carry: Vec<u8>,
}

impl Reading {
    /// Cuts the next piece of the text, `bytes`; on the text's last piece, ends it and answers
    /// its definitions.
    fn cut(&mut self, bytes: &[u8], last: bool) -> Result<Option<Vec<MarkdownDefinition>>, Error> {
        self.carry.extend_from_slice(bytes);
        let valid = match str::from_utf8(&self.carry) {
            Ok(text) => text.len(),
            Err(error) if !last && error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err(Error::Internal),
        };
        let text = str::from_utf8(&self.carry[..valid]).map_err(|_| Error::Internal)?;
        let outline = &mut self.outline;
        let mut each = |window, text: String| outline.push(window, &text);
        self.cutting.push(text, &mut each)?;
        let definitions = if last {
            Some(self.cutting.finish(&mut each)?)
        } else {
            None
        };
        self.carry.drain(..valid);
        Ok(definitions)
    }
}

impl Outline {
    /// Adds the rows of `window`, whose text is `text`.
    fn push(&mut self, window: MarkdownWindow, text: &str) -> Result<(), Error> {
        let blocks = if self.rows.len() < MAX_ROWS {
            blocks(&window.context, text)
        } else {
            Vec::new()
        };
        let mut pieces = pieces(&blocks, !window.open.is_empty());
        for piece in &mut pieces {
            let shown = piece.heading.as_deref().map_or(0, json_text_bytes)
                + piece.card.as_deref().map_or(0, json_text_bytes);
            if self.text_bytes + shown > MAX_OUTLINE_TEXT_BYTES {
                piece.heading = None;
                piece.card = None;
            } else {
                self.text_bytes += shown;
            }
        }
        let open_kind = match window.open.first() {
            Some(MarkdownContainer::Quote) => RowKind::BlockQuote,
            Some(MarkdownContainer::List | MarkdownContainer::Item) => RowKind::List,
            Some(MarkdownContainer::Code) => RowKind::Code,
            Some(MarkdownContainer::Table) => RowKind::Table,
            _ => RowKind::Paragraph,
        };
        let starts = |offset: usize| {
            let mut byte = window.byte_start.get();
            let mut scalar = window.scalar_start.get();
            let mut utf16 = window.utf16_start.get();
            byte += offset as u64;
            for ch in text[..offset].chars() {
                scalar += 1;
                utf16 += ch.len_utf16() as u64;
            }
            (byte, scalar, utf16)
        };
        let ends: Vec<usize> = pieces.iter().skip(1).map(|piece| piece.start).collect();
        let last = pieces.len() - 1;
        for (index, piece) in pieces.into_iter().enumerate() {
            let (byte, scalar, utf16) = starts(piece.start);
            let end = ends.get(index).copied().unwrap_or(text.len());
            let (end_byte, _, end_utf16) = starts(end);
            let next_line = if index == last {
                window.next_line.as_ref().map(|line| MarkdownNextLine {
                    byte_end: line.byte_end,
                    utf16_end: line.utf16_end,
                    context: line.context.clone(),
                    text: None,
                })
            } else {
                let (line_byte, _, line_utf16) = starts(end + first_line(&text[end..]));
                Some(MarkdownNextLine {
                    byte_end: count(line_byte)?,
                    utf16_end: count(line_utf16)?,
                    context: String::new(),
                    text: None,
                })
            };
            let first = index == 0;
            self.rows.push(ReportOutlineRow {
                window: MarkdownWindow {
                    byte_start: count(byte)?,
                    scalar_start: count(scalar)?,
                    utf16_start: count(utf16)?,
                    byte_end: count(end_byte)?,
                    utf16_end: count(end_utf16)?,
                    context: if first {
                        window.context.clone()
                    } else {
                        String::new()
                    },
                    open: if first {
                        window.open.clone()
                    } else {
                        Vec::new()
                    },
                    open_starts: if first {
                        window.open_starts.clone()
                    } else {
                        Vec::new()
                    },
                    facts: window.facts.clone(),
                    forced: first && window.forced,
                    footnotes_before: window.footnotes_before,
                    footnotes: window
                        .footnotes
                        .iter()
                        .map(|footnote| MarkdownFootnote {
                            label: footnote.label.clone(),
                            number: footnote.number,
                        })
                        .collect(),
                    definitions: window
                        .definitions
                        .iter()
                        .map(|definition| MarkdownDefinitionUse {
                            label: definition.label.clone(),
                            referenced: definition.referenced,
                        })
                        .collect(),
                    next_line,
                    text: None,
                },
                kind: piece
                    .kind
                    .unwrap_or(if first { open_kind } else { RowKind::Paragraph }),
                heading_level: piece
                    .level
                    .map(|level| count(u64::from(level)))
                    .transpose()?,
                heading_markdown: piece.heading,
                card_markdown: piece.card,
            });
        }
        Ok(())
    }
}

/// One row's part of a window: from `start`, the blocks it holds, its kind when it is one
/// block of its own, and its outline text.
#[derive(Default)]
struct Piece {
    start: usize,
    blocks: usize,
    kind: Option<RowKind>,
    level: Option<u8>,
    heading: Option<String>,
    card: Option<String>,
}

/// The top-level blocks that start in a window's text, read after its context lines, with each
/// card line and Location field marked. A block open at the window's start is not one of them.
fn blocks(context: &str, window: &str) -> Vec<DisplayBlock> {
    let text = format!("{context}{window}");
    let mut blocks = Vec::new();
    let mut depth = 0_usize;
    for (event, range) in Parser::new_ext(&text, REPORT_MARKDOWN).into_offset_iter() {
        let kind = match &event {
            Event::Start(tag) if depth == 0 => Some(match tag {
                Tag::Heading { level, .. } => DisplayBlockKind::Heading(*level as u8),
                Tag::Table(_) => DisplayBlockKind::Table,
                Tag::BlockQuote(_) => DisplayBlockKind::BlockQuote,
                Tag::CodeBlock(_) => DisplayBlockKind::Code,
                Tag::List(..) => DisplayBlockKind::List,
                _ => DisplayBlockKind::Paragraph,
            }),
            Event::Rule if depth == 0 => Some(DisplayBlockKind::Rule),
            _ => None,
        };
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        let Some(range) = range
            .start
            .checked_sub(context.len())
            .map(|start| start..range.end - context.len())
        else {
            continue;
        };
        let (Some(kind), Ok(start), Ok(end)) =
            (kind, u32::try_from(range.start), u32::try_from(range.end))
        else {
            continue;
        };
        let heading = matches!(kind, DisplayBlockKind::Heading(1..=3))
            .then(|| window[range].trim_end())
            .filter(|heading| heading.len() <= MAX_DISPLAY_HEADING_BYTES)
            .map(str::to_owned);
        blocks.push(DisplayBlock {
            byte_start: start,
            byte_end: end,
            scalar_start: 0,
            utf16_start: 0,
            kind,
            heading_markdown: heading,
            card_markdown: None,
        });
    }
    cards::mark(window, &mut blocks);
    blocks
}

/// A window's rows: each heading of level 1 to 3, card line, Location field and table alone,
/// and each run of other blocks between them as one, the first from the window's start, which
/// holds the block the window `continued` from the one before.
fn pieces(blocks: &[DisplayBlock], continued: bool) -> Vec<Piece> {
    let mut pieces = vec![Piece {
        blocks: usize::from(continued),
        ..Piece::default()
    }];
    let mut alone_before = false;
    for block in blocks {
        let alone = block.heading_markdown.is_some()
            || block.card_markdown.is_some()
            || block.kind == DisplayBlockKind::Table;
        if (alone || alone_before) && pieces.last().is_some_and(|piece| piece.blocks > 0) {
            pieces.push(Piece {
                start: block.byte_start as usize,
                ..Piece::default()
            });
        }
        let Some(piece) = pieces.last_mut() else {
            break;
        };
        piece.blocks += 1;
        if alone {
            piece.kind = Some(row_kind(block.kind));
            if let DisplayBlockKind::Heading(level) = block.kind {
                piece.level = Some(level);
            }
            piece.heading.clone_from(&block.heading_markdown);
            piece.card.clone_from(&block.card_markdown);
        }
        alone_before = alone;
    }
    pieces
}

fn row_kind(kind: DisplayBlockKind) -> RowKind {
    match kind {
        DisplayBlockKind::Paragraph => RowKind::Paragraph,
        DisplayBlockKind::Heading(_) => RowKind::Heading,
        DisplayBlockKind::BlockQuote => RowKind::BlockQuote,
        DisplayBlockKind::Code => RowKind::Code,
        DisplayBlockKind::List => RowKind::List,
        DisplayBlockKind::Rule => RowKind::Rule,
        DisplayBlockKind::Table => RowKind::Table,
    }
}

/// The bytes of a text's first line, with its line ending.
fn first_line(text: &str) -> usize {
    match text.find(['\n', '\r']) {
        Some(at) if text[at..].starts_with("\r\n") => at + 2,
        Some(at) => at + 1,
        None => text.len(),
    }
}

/// About the bytes `rows` take in a JSON answer.
fn reply_bytes(rows: &[ReportOutlineRow]) -> usize {
    rows.iter()
        .map(|row| {
            let window = &row.window;
            640 + json_text_bytes(&window.context)
                + row.heading_markdown.as_deref().map_or(0, json_text_bytes)
                + row.card_markdown.as_deref().map_or(0, json_text_bytes)
                + window
                    .footnotes
                    .iter()
                    .map(|footnote| 64 + json_text_bytes(&footnote.label))
                    .sum::<usize>()
                + window
                    .definitions
                    .iter()
                    .map(|definition| 64 + json_text_bytes(&definition.label))
                    .sum::<usize>()
        })
        .sum()
}
