//! A long Markdown text cut into blocks for the browser's reader, and those blocks as the API's.
//!
//! Bounded, whole-line windows and two-block settling. The source stays verbatim. ReviewQ uses
//! the pinned parser's native offset events, records block kinds and original source
//! coordinates, and leaves unsafe cuts to the full reader.

use reviewq_protocol::api::reports::table::PreparedTable;
use reviewq_protocol::api::reports::{self as dto, DisplayFallback, DocumentDisplay};
use reviewq_protocol::ids::numbers::SafeCount;
use satteri_pulldown_cmark::{Event, Parser, Tag};

use super::parse::REPORT_MARKDOWN;
use super::{MAX_MARKDOWN_LINE_BYTES, MAX_PARSE_NODES};
use crate::Error;

pub const MAX_DISPLAY_BLOCKS: usize = 512;
pub const MAX_DISPLAY_HEADING_BYTES: usize = 1024;
pub const MAX_DISPLAY_HEADINGS_BYTES: usize = 16 * 1024;
/// Every card lead in a layout together, counted as escaped JSON text. A report over it
/// carries no card leads, and the findings list reads the whole report instead. Sized by
/// arithmetic, not measurement: with escaping growing other text at most sixfold, the
/// largest opening window (64 KiB of blocks, 512 layout records, 16 KiB of headings and this
/// budget) comes to about 590 KiB, under the route's 640 KiB answer.
pub const MAX_DISPLAY_CARD_LEADS_BYTES: usize = 16 * 1024;
pub const MAX_WINDOW_JSON_BYTES: usize = 640 * 1024;
const CUT_WINDOW_BYTES: usize = 64 * 1024;
const SETTLE_LAG_BLOCKS: usize = 2;
const MAX_EVENTS: usize = 12_000;
const MAX_DEPTH: usize = 48;
const MAX_TABLE_ROWS: usize = 128;

pub enum DisplayIndex {
    Indexed(DisplayLayout),
    Fallback(DisplayFallback),
}

pub struct DisplayLayout {
    pub byte_length: u32,
    pub scalar_length: u32,
    pub utf16_length: u32,
    pub blocks: Vec<DisplayBlock>,
}

pub struct DisplayWindowBlock {
    pub span: DisplayBlock,
    pub markdown: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayBlockKind {
    Paragraph,
    Heading(u8),
    BlockQuote,
    Code,
    List,
    Rule,
    Table,
}

/// Half-open original UTF-8 byte range and the matching scalar and UTF-16 starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayBlock {
    pub byte_start: u32,
    pub byte_end: u32,
    pub scalar_start: u32,
    pub utf16_start: u32,
    pub kind: DisplayBlockKind,
    pub heading_markdown: Option<String>,
    /// On a finding card's card line or Location field in a report: its leading Markdown,
    /// which the findings list reads.
    pub card_markdown: Option<String>,
}

struct BlockStart {
    byte: usize,
    kind: DisplayBlockKind,
    events: usize,
    heading_end: Option<usize>,
    table_rows: usize,
    table_cells: usize,
    expected_cells: usize,
    literal_markers: usize,
}

impl BlockStart {
    fn browser_nodes(&self) -> usize {
        // Budget for elements and whitespace introduced when converting Markdown
        // to HTML, potential GFM literal links, and ragged table cell padding.
        let missing_cells = self.expected_cells.saturating_sub(self.table_cells);
        2 + 4 * (self.events + self.literal_markers) + 2 * missing_cells
    }
}

/// How the caller's reader renders raw HTML, which decides whether HTML can be cut out of its
/// document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HtmlRendering {
    /// Report text, whose reader shows HTML as text: an HTML block reads as a paragraph and
    /// inline HTML as words, so neither needs the rest of the document.
    Text,
    /// Transcripts, whose reader renders HTML as markup that can open in one block and close
    /// in another, so any HTML leaves the document to the full reader.
    Markup,
}

#[derive(Default)]
struct Coordinate {
    scalar: u32,
    utf16: u32,
}

impl Coordinate {
    fn advance(&mut self, source: &str) {
        for ch in source.chars() {
            self.scalar += 1;
            self.utf16 += ch.len_utf16() as u32;
        }
    }
}

enum Marker {
    Empty,
    NoninitialOrdered,
}

/// The bytes `text` takes inside a JSON string.
pub fn json_text_bytes(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0..0x20 => 6,
            _ => 1,
        })
        .sum()
}

/// Index a complete, verified UTF-8 buffer already admitted by the rich source envelope,
/// for a reader that renders raw HTML as markup, such as a transcript's: any HTML falls back
/// to the whole document. Run this operation on a blocking worker.
pub fn build_display_index(source: &str) -> DisplayIndex {
    display_index(source, HtmlRendering::Markup)
}

/// Index `source` for a reader that renders raw HTML as `html` says: `build_display_index`
/// for `Markup` and `build_report_display_index` for `Text`. For a caller that serves both.
pub(crate) fn display_index(source: &str, html: HtmlRendering) -> DisplayIndex {
    match cut(source, html) {
        Ok(layout) => DisplayIndex::Indexed(layout),
        Err(reason) => DisplayIndex::Fallback(reason),
    }
}

pub fn remove_tables(blocks: &mut [dto::DisplayBlock]) {
    for block in blocks {
        if let Some(display) = &mut block.display {
            display.table = None;
            if display.drawings.is_empty() {
                block.display = None;
            }
        }
    }
}

pub fn project_block(
    block: DisplayWindowBlock,
    display: Option<dto::DocumentDisplay>,
) -> Result<dto::DisplayBlock, Error> {
    let (kind, heading_level) = project_kind(block.span.kind)?;
    Ok(dto::DisplayBlock {
        byte_start: count(u64::from(block.span.byte_start))?,
        byte_end: count(u64::from(block.span.byte_end))?,
        scalar_start: count(u64::from(block.span.scalar_start))?,
        utf16_start: count(u64::from(block.span.utf16_start))?,
        kind,
        heading_level,
        markdown: block.markdown,
        display,
    })
}

pub fn project_layout(layout: DisplayLayout) -> Result<dto::DisplayLayout, Error> {
    Ok(dto::DisplayLayout {
        byte_length: count(u64::from(layout.byte_length))?,
        scalar_length: count(u64::from(layout.scalar_length))?,
        utf16_length: count(u64::from(layout.utf16_length))?,
        blocks: layout
            .blocks
            .into_iter()
            .map(|block| {
                let (kind, heading_level) = project_kind(block.kind)?;
                Ok(dto::DisplayLayoutBlock {
                    byte_start: count(u64::from(block.byte_start))?,
                    byte_end: count(u64::from(block.byte_end))?,
                    scalar_start: count(u64::from(block.scalar_start))?,
                    utf16_start: count(u64::from(block.utf16_start))?,
                    kind,
                    heading_level,
                    heading_markdown: block.heading_markdown,
                    card_markdown: block.card_markdown,
                })
            })
            .collect::<Result<_, Error>>()?,
    })
}

pub fn attach(display: &mut Option<DocumentDisplay>, table: PreparedTable) {
    display
        .get_or_insert_with(|| DocumentDisplay {
            drawings: Vec::new(),
            table: None,
        })
        .table = Some(table);
}

pub(super) fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}

fn cut(source: &str, html: HtmlRendering) -> Result<DisplayLayout, DisplayFallback> {
    // The parser strips a leading BOM on each parse. Bare CR and NUL also need
    // special browser handling. Keep those inputs on the existing reader.
    if source.contains(['\u{feff}', '\0'])
        || source
            .as_bytes()
            .iter()
            .enumerate()
            .any(|(index, byte)| *byte == b'\r' && source.as_bytes().get(index + 1) != Some(&b'\n'))
    {
        return Err(DisplayFallback::UnsupportedSource);
    }
    for line in source.split('\n') {
        if line.len() > MAX_MARKDOWN_LINE_BYTES
            && line.encode_utf16().count() > MAX_MARKDOWN_LINE_BYTES
        {
            return Err(DisplayFallback::DocumentBudget);
        }
        // Empty markers can change the interpretation of their own container
        // or its neighbors, including when the block starts the document.
        if matches!(context_sensitive_marker(line), Some(Marker::Empty)) {
            return Err(DisplayFallback::DocumentContext);
        }
    }
    // The caller has applied the report byte, line and line-width envelope.
    // Nonfinal windows defer the last two children while more source is available.
    let mut blocks = Vec::new();
    let mut from = 0;
    let mut coordinate = Coordinate::default();
    let mut heading_bytes = 0;
    let mut total_events = 0;
    let mut browser_nodes = 1;
    while from < source.len() {
        let mut window_bytes = CUT_WINDOW_BYTES;
        loop {
            let to = window_end(source, from, window_bytes)?;
            let window = &source[from..to];
            let candidates = parse_window(window, html)?;
            let finished = to == source.len();
            let keep = if finished {
                candidates.len()
            } else {
                candidates.len().saturating_sub(SETTLE_LAG_BLOCKS)
            };
            if keep == 0 {
                if finished {
                    return Err(DisplayFallback::InvalidBoundary);
                }
                window_bytes *= 2;
                continue;
            }
            let mut previous_end = 0;
            for (index, start) in candidates[..keep].iter().enumerate() {
                let end = candidates
                    .get(index + 1)
                    .map_or(window.len(), |next| next.byte);
                if start.byte < previous_end || start.byte >= end {
                    return Err(DisplayFallback::InvalidBoundary);
                }
                let bytes = end - start.byte;
                if blocks.len() == MAX_DISPLAY_BLOCKS
                    || bytes > CUT_WINDOW_BYTES
                    || start.table_rows > MAX_TABLE_ROWS
                {
                    return Err(DisplayFallback::LayoutBudget);
                }
                // An ordered marker other than 1 can open a list in an
                // isolated slice even when it could not interrupt a paragraph.
                let first_line = window[start.byte..end].lines().next().unwrap_or_default();
                if !blocks.is_empty() && context_sensitive_marker(first_line).is_some() {
                    return Err(DisplayFallback::DocumentContext);
                }
                let heading_markdown = if let Some(heading_end) = start.heading_end {
                    let heading = window
                        .get(start.byte..heading_end)
                        .filter(|_| heading_end <= end)
                        .ok_or(DisplayFallback::InvalidBoundary)?;
                    heading_bytes += heading.len();
                    if heading.len() > MAX_DISPLAY_HEADING_BYTES
                        || heading_bytes > MAX_DISPLAY_HEADINGS_BYTES
                    {
                        return Err(DisplayFallback::LayoutBudget);
                    }
                    Some(heading.to_owned())
                } else {
                    None
                };
                coordinate.advance(&window[previous_end..start.byte]);
                blocks.push(DisplayBlock {
                    byte_start: (from + start.byte) as u32,
                    byte_end: (from + end) as u32,
                    scalar_start: coordinate.scalar,
                    utf16_start: coordinate.utf16,
                    kind: start.kind,
                    heading_markdown,
                    card_markdown: None,
                });
                coordinate.advance(&window[start.byte..end]);
                previous_end = end;
                total_events += start.events;
                browser_nodes += start.browser_nodes();
                if total_events > MAX_EVENTS || browser_nodes > MAX_PARSE_NODES {
                    return Err(DisplayFallback::ParserBudget);
                }
            }
            from += previous_end;
            break;
        }
    }
    if blocks.is_empty() {
        return Err(DisplayFallback::InvalidBoundary);
    }
    Ok(DisplayLayout {
        byte_length: source.len() as u32,
        scalar_length: coordinate.scalar,
        utf16_length: coordinate.utf16,
        blocks,
    })
}

fn project_kind(
    kind: DisplayBlockKind,
) -> Result<(dto::DisplayBlockKind, Option<SafeCount>), Error> {
    use reviewq_protocol::api::reports::DisplayBlockKind as Kind;
    let (kind, heading_level) = match kind {
        DisplayBlockKind::Paragraph => (Kind::Paragraph, None),
        DisplayBlockKind::Heading(level) => (Kind::Heading, Some(level)),
        DisplayBlockKind::BlockQuote => (Kind::BlockQuote, None),
        DisplayBlockKind::Code => (Kind::Code, None),
        DisplayBlockKind::List => (Kind::List, None),
        DisplayBlockKind::Rule => (Kind::Rule, None),
        DisplayBlockKind::Table => (Kind::Table, None),
    };
    Ok((
        kind,
        heading_level
            .map(|level| count(u64::from(level)))
            .transpose()?,
    ))
}

fn context_sensitive_marker(mut line: &str) -> Option<Marker> {
    line = line.trim_ascii();
    while let Some(quoted) = line.strip_prefix('>') {
        line = quoted.trim_ascii_start();
    }
    let marker_end = line.find([' ', '\t']).unwrap_or(line.len());
    let (marker, content) = line.split_at(marker_end);
    match marker.as_bytes() {
        [b'*' | b'+' | b'-'] if content.is_empty() => Some(Marker::Empty),
        [number @ .., b'.' | b')']
            if (1..=9).contains(&number.len()) && number.iter().all(u8::is_ascii_digit) =>
        {
            if content.is_empty() {
                Some(Marker::Empty)
            } else if number != b"1" {
                Some(Marker::NoninitialOrdered)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn window_end(source: &str, from: usize, bytes: usize) -> Result<usize, DisplayFallback> {
    let to = from + bytes.min(source.len() - from);
    if to == source.len() {
        return Ok(to);
    }
    source.as_bytes()[from..to]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map(|index| from + index + 1)
        .ok_or(DisplayFallback::InvalidBoundary)
}

fn parse_window(window: &str, html: HtmlRendering) -> Result<Vec<BlockStart>, DisplayFallback> {
    let parser = Parser::new_ext(window, REPORT_MARKDOWN);
    if parser.reference_definitions().iter().next().is_some() {
        return Err(DisplayFallback::DocumentContext);
    }
    let mut blocks = Vec::new();
    let mut depth = 0_usize;
    let mut table_columns = 0;
    for (event_count, (event, range)) in parser.into_offset_iter().enumerate() {
        if event_count == MAX_EVENTS {
            return Err(DisplayFallback::ParserBudget);
        }
        let table_row = matches!(event, Event::Start(Tag::TableRow));
        if let Event::Start(Tag::Table(columns)) = &event {
            table_columns = columns.len();
        }
        let expected_cells = if table_row || matches!(event, Event::Start(Tag::TableHead)) {
            table_columns
        } else {
            0
        };
        let table_cell = matches!(event, Event::Start(Tag::TableCell));
        let literal_markers = if let Event::Text(value) = &event {
            value
                .bytes()
                .filter(|byte| matches!(byte, b'@' | b':' | b'.'))
                .count()
        } else {
            0
        };
        let kind = match event {
            Event::Start(Tag::FootnoteDefinition(_)) | Event::FootnoteReference(_) => {
                return Err(DisplayFallback::DocumentContext);
            }
            Event::Start(Tag::HtmlBlock) | Event::Html(_) | Event::InlineHtml(_)
                if html == HtmlRendering::Markup =>
            {
                return Err(DisplayFallback::DocumentContext);
            }
            Event::Start(ref tag) => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(DisplayFallback::ParserBudget);
                }
                if depth == 1 {
                    Some(block_kind(tag)?)
                } else {
                    None
                }
            }
            Event::End(_) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(DisplayFallback::InvalidBoundary)?;
                None
            }
            Event::Rule if depth == 0 => Some(DisplayBlockKind::Rule),
            _ if depth == 0 => return Err(DisplayFallback::InvalidBoundary),
            _ => None,
        };
        if let Some(kind) = kind {
            let prefix = window
                .get(..range.start)
                .ok_or(DisplayFallback::InvalidBoundary)?;
            let byte = prefix.rfind('\n').map_or(0, |index| index + 1);
            if blocks
                .last()
                .is_some_and(|previous: &BlockStart| byte <= previous.byte)
            {
                return Err(DisplayFallback::InvalidBoundary);
            }
            blocks.push(BlockStart {
                byte,
                kind,
                events: 0,
                heading_end: matches!(kind, DisplayBlockKind::Heading(1..=3)).then_some(range.end),
                table_rows: 0,
                table_cells: 0,
                expected_cells: 0,
                literal_markers: 0,
            });
        }
        if let Some(block) = blocks.last_mut() {
            block.events += 1;
            block.table_rows += usize::from(table_row);
            block.table_cells += usize::from(table_cell);
            block.expected_cells += expected_cells;
            block.literal_markers += literal_markers;
        }
    }
    if depth != 0 {
        return Err(DisplayFallback::InvalidBoundary);
    }
    Ok(blocks)
}

fn block_kind(tag: &Tag<'_>) -> Result<DisplayBlockKind, DisplayFallback> {
    Ok(match tag {
        // Reached only for `HtmlRendering::Text`, whose reader shows the block as a paragraph.
        Tag::Paragraph | Tag::HtmlBlock => DisplayBlockKind::Paragraph,
        Tag::Heading { level, .. } => DisplayBlockKind::Heading(*level as u8),
        Tag::BlockQuote(_) => DisplayBlockKind::BlockQuote,
        Tag::CodeBlock(_) => DisplayBlockKind::Code,
        Tag::List(..) => DisplayBlockKind::List,
        Tag::Table(_) => DisplayBlockKind::Table,
        _ => return Err(DisplayFallback::InvalidBoundary),
    })
}
