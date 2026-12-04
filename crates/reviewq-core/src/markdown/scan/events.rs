//! One parse of a window's context lines and unsettled text: its top-level blocks, where a cut
//! may fall inside a block, and the labels and definitions it passes.

use std::ops::Range;

use satteri_pulldown_cmark::{BrokenLink, CowStr, Event, LinkType, Parser, Tag, TagEnd};

use super::opened::{Leaf, Opened, open};
use super::projection::Token;
use super::rule::{after_empty_line, line_start, next_line};
use super::state::Held;
use crate::markdown::REPORT_MARKDOWN;
use crate::markdown::is_mermaid;
use reviewq_protocol::api::markdown::MarkdownContainer;

/// The elements HTML gives no closing tag.
const VOID_ELEMENTS: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// A top-level block of a parse, from the start of its first line to its end.
pub(super) struct Block {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: BlockKind,
    pub(super) nodes: usize,
    pub(super) diagrams: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BlockKind {
    Paragraph,
    Html,
    Footnote,
    Table { leading_pipe: bool },
    Other,
}

/// Where a cut may fall inside a block, with the innermost block open there.
#[derive(Clone, Copy)]
pub(super) struct Site {
    pub(super) at: usize,
    pub(super) kind: SiteKind,
    pub(super) top: Option<u32>,
    /// For a site between children, how many children of `top` come before it.
    pub(super) before: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SiteKind {
    /// Between two children of the container `top`.
    Children,
    /// Between two lines of the leaf `top`.
    Lines,
    /// Inside a line of the leaf `top`.
    InLine,
}

/// Every site a parse passes and where each block it opened ends, for the gate that lists every
/// cut the rule allows in a whole text.
#[derive(Default)]
pub(super) struct Listing {
    pub(super) sites: Vec<Site>,
    pub(super) ends: Vec<usize>,
}

/// A label the parse passes at a byte.
pub(super) struct Found {
    pub(super) at: usize,
    pub(super) label: String,
}

/// A link definition the parse passes, written as one definition line.
pub(super) struct FoundDefinition {
    pub(super) at: usize,
    pub(super) label: String,
    pub(super) dest: String,
    pub(super) title: String,
    pub(super) markdown: String,
}

pub(super) struct Parsed {
    pub(super) blocks: Vec<Block>,
    /// Where each CR after the window's start is, in order.
    pub(super) carriages: Vec<usize>,
    pub(super) definitions: Vec<FoundDefinition>,
    pub(super) footnotes: Vec<Found>,
    pub(super) references: Vec<Found>,
    pub(super) opened: Vec<Opened>,
    /// The latest cut site inside a block at or before the limit.
    pub(super) site: Option<Site>,
    /// The innermost block open at the limit, for a cut inside a line.
    pub(super) at_limit: Option<u32>,
    /// The inline spans that start at or before the limit, each from its first byte to its end:
    /// emphasis, strong, links, code spans and inline HTML from a tag to its closing tag.
    pub(super) spans: Vec<Range<usize>>,
    /// The level of a heading that starts in the context lines: the paragraph they replay
    /// turned out to be a setext heading.
    pub(super) setext: Option<u8>,
}

/// The start of the line of each event's first byte, found from the last one's, since a parse's
/// starts only grow, so finding them all reads the text once.
#[derive(Default)]
struct Lines {
    at: usize,
    start: usize,
}

impl Lines {
    fn start(&mut self, text: &str, at: usize) -> usize {
        if at < self.at {
            return line_start(text, at);
        }
        if let Some(index) = text[self.at..at].rfind(['\n', '\r']) {
            self.start = self.at + index + 1;
        }
        self.at = at;
        self.start
    }
}

/// One frame of the parse's stack: a block or an inline span.
struct Frame {
    opened: Option<u32>,
    children: usize,
    block: bool,
    code: bool,
    html: bool,
    paragraph: bool,
    table: bool,
    item: bool,
    /// The paragraph a tight list item's text is, which the parser gives no event.
    tight: bool,
}

/// Parses `text`, whose window starts at byte `window`. Sites inside blocks are listed up to
/// `limit`, and a site between two lines of a paragraph only up to `paragraph_limit`, so every
/// inline span shorter than a window that crosses it closes inside this parse and is seen open.
/// No cut falls past `limit`, so the parse stops at the first top-level block that starts past
/// it, and lists no definition or label past it: every block before it still has a later one.
/// With `tokens`, it keeps the events a window's displayed text is read from; with `listing`,
/// every site it passes.
pub(super) fn parse(
    text: &str,
    window: usize,
    (limit, paragraph_limit): (usize, usize),
    held: &Held,
    seen: usize,
    (mut tokens, mut listing): (Option<&mut Vec<Token>>, Option<&mut Listing>),
) -> Parsed {
    // The parser drops a leading byte-order mark and counts offsets without it.
    let skip = text.len() - text.trim_start_matches('\u{feff}').len();
    let source = &text[skip..];
    let parser = Parser::new_with_broken_link_callback(
        source,
        REPORT_MARKDOWN,
        Some(|link: BrokenLink<'_>| {
            held.definition(&link.reference, seen)
                .map(|(dest, title)| (CowStr::Boxed(dest.into()), CowStr::Boxed(title.into())))
        }),
    );
    let mut definitions = parser
        .reference_definitions()
        .iter()
        .map(|(label, definition)| FoundDefinition {
            at: definition.span.start + skip,
            label: label.to_owned(),
            dest: definition.dest.to_string(),
            title: definition.title.as_deref().unwrap_or_default().to_owned(),
            markdown: definition_line(label, &definition.dest, definition.title.as_deref()),
        })
        .filter(|definition| (window..=limit).contains(&definition.at))
        .collect::<Vec<_>>();
    definitions.sort_by_key(|definition| definition.at);
    let mut parsed = Parsed {
        blocks: Vec::new(),
        carriages: text[window..]
            .match_indices('\r')
            .map(|(index, _)| window + index)
            .collect(),
        definitions,
        footnotes: Vec::new(),
        references: Vec::new(),
        opened: Vec::new(),
        site: None,
        at_limit: None,
        spans: Vec::new(),
        setext: None,
    };
    // The table whose cells are being measured, the cell's column and its characters.
    let mut measuring: Option<(usize, usize, u32)> = None;
    let mut frames: Vec<Frame> = Vec::new();
    let mut inline_open = 0_usize;
    let mut html_open: Vec<(usize, String)> = Vec::new();
    let mut lines = Lines::default();
    for (event, range) in parser.into_offset_iter() {
        let range = range.start + skip..range.end + skip;
        if let Some(tokens) = tokens.as_deref_mut()
            && let Some(token) = Token::of(&event, range.clone())
        {
            tokens.push(token);
        }
        tight_text(
            &event,
            (range.start, limit),
            (&mut frames, &mut parsed.opened),
            listing.as_deref_mut(),
        );
        if range.start <= limit {
            parsed.at_limit = frames.iter().rev().find_map(|frame| frame.opened);
            inline_span(&event, &range, &mut html_open, &mut parsed.spans);
            measure(&event, &mut measuring, &mut parsed.opened);
        }
        if let Event::Start(Tag::Heading { level, .. }) = &event
            && range.start < window
        {
            parsed.setext = Some(*level as u8);
        }
        match event {
            Event::Start(tag) => {
                let block = is_block(&tag);
                if !block {
                    inline_open += 1;
                    if let Tag::Link {
                        link_type:
                            LinkType::Reference
                            | LinkType::ReferenceUnknown
                            | LinkType::Collapsed
                            | LinkType::CollapsedUnknown
                            | LinkType::Shortcut
                            | LinkType::ShortcutUnknown,
                        id,
                        ..
                    } = &tag
                    {
                        parsed.references.push(Found {
                            at: range.start,
                            label: id.to_string(),
                        });
                    }
                }
                let line = lines.start(text, range.start);
                if block && let Some(parent) = frames.last_mut() {
                    let between = parent.children > 0
                        && parent.opened.is_some_and(|opened| {
                            let kind = parsed.opened[opened as usize].kind;
                            matches!(
                                kind,
                                MarkdownContainer::List
                                    | MarkdownContainer::Item
                                    | MarkdownContainer::Quote
                                    | MarkdownContainer::Footnote
                                    | MarkdownContainer::Table
                            )
                        });
                    if between
                        && line > window
                        && line <= limit
                        && !after_interrupting_html(text, &parsed.blocks)
                    {
                        let site = Site {
                            at: line,
                            kind: if parent.table {
                                SiteKind::Lines
                            } else {
                                SiteKind::Children
                            },
                            top: parent.opened,
                            before: parent.children,
                        };
                        offer(&mut parsed.site, listing.as_deref_mut(), site);
                    }
                    parent.children += 1;
                }
                if frames.is_empty() {
                    parsed.blocks.push(Block {
                        start: line,
                        end: range.end,
                        kind: block_kind(text, line, &tag),
                        nodes: 0,
                        diagrams: 0,
                    });
                    if line > limit {
                        break;
                    }
                }
                if let Some(top) = parsed.blocks.last_mut() {
                    top.nodes += 1;
                    if let Tag::CodeBlock(kind) = &tag
                        && is_mermaid(kind)
                    {
                        top.diagrams += 1;
                    }
                }
                let parent = frames.iter().rev().find_map(|frame| frame.opened);
                let index = frames
                    .last()
                    .map_or(0, |frame| frame.children.saturating_sub(1));
                let opened = (block && range.start <= limit)
                    .then(|| open(text, &tag, range.clone(), (&parsed.opened, parent, index)))
                    .flatten()
                    .map(|opened| {
                        if opened.kind == MarkdownContainer::Table && range.start >= window {
                            measuring = Some((parsed.opened.len(), 0, 0));
                        }
                        parsed.opened.push(opened);
                        if let Some(listing) = listing.as_deref_mut() {
                            listing.ends.push(range.end);
                        }
                        (parsed.opened.len() - 1) as u32
                    });
                if let Tag::FootnoteDefinition(label) = &tag {
                    parsed.footnotes.push(Found {
                        at: range.start,
                        label: label.to_string(),
                    });
                }
                frames.push(Frame {
                    opened,
                    children: 0,
                    block,
                    code: matches!(tag, Tag::CodeBlock(_)),
                    html: matches!(tag, Tag::HtmlBlock),
                    paragraph: matches!(tag, Tag::Paragraph),
                    table: matches!(tag, Tag::Table(_)),
                    item: matches!(tag, Tag::Item),
                    tight: false,
                });
            }
            Event::End(end) => {
                if let Some(frame) = frames.pop()
                    && !frame.block
                {
                    inline_open = inline_open.saturating_sub(1);
                }
                // A table's head is one child, and its body rows are its other children.
                if matches!(end, TagEnd::TableHead)
                    && let Some(table) = frames.last_mut()
                {
                    table.children = 1;
                }
                if let Some(top) = parsed.blocks.last_mut() {
                    top.nodes += 1;
                }
            }
            Event::Text(_) | Event::Html(_)
                if frames.last().is_some_and(|frame| frame.code || frame.html) =>
            {
                let top = frames.last().and_then(|frame| frame.opened);
                line_sites(
                    text,
                    &range,
                    (window, limit),
                    top,
                    (&mut parsed.site, listing.as_deref_mut()),
                );
            }
            Event::SoftBreak | Event::HardBreak
                if inline_open == 0
                    && html_open.is_empty()
                    && frames
                        .iter()
                        .rev()
                        .find(|frame| frame.block)
                        .is_some_and(|frame| frame.paragraph) =>
            {
                if let Some(at) = next_line(text, range.start)
                    && at > window
                    && at <= paragraph_limit
                    && !after_interrupting_html(text, &parsed.blocks)
                {
                    let site = Site {
                        at,
                        kind: SiteKind::Lines,
                        top: frames.iter().rev().find_map(|frame| frame.opened),
                        before: 0,
                    };
                    offer(&mut parsed.site, listing.as_deref_mut(), site);
                }
            }
            Event::FootnoteReference(label) => {
                parsed.footnotes.push(Found {
                    at: range.start,
                    label: label.to_string(),
                });
            }
            Event::Rule if frames.is_empty() => {
                let start = lines.start(text, range.start);
                parsed.blocks.push(Block {
                    start,
                    end: range.end,
                    kind: BlockKind::Other,
                    nodes: 1,
                    diagrams: 0,
                });
                if start > limit {
                    break;
                }
            }
            Event::Text(ref value) => {
                if let Some(top) = parsed.blocks.last_mut() {
                    // Literal links the page's GFM step may add.
                    top.nodes += 1 + value
                        .bytes()
                        .filter(|byte| matches!(byte, b'@' | b':' | b'.'))
                        .count();
                }
            }
            _ => {
                if let Some(top) = parsed.blocks.last_mut() {
                    top.nodes += 1;
                }
            }
        }
    }
    for block in &mut parsed.blocks {
        block.nodes = super::cutter::browser_nodes(block.nodes, 0, 0);
    }
    parsed
}

/// Opens a paragraph for a tight list item's text at its first inline event, at or before
/// `limit`, and closes it at the item's next block or its end, as the page's parser reads it.
fn tight_text(
    event: &Event<'_>,
    (at, limit): (usize, usize),
    (frames, opened): (&mut Vec<Frame>, &mut Vec<Opened>),
    listing: Option<&mut Listing>,
) {
    let closes = matches!(event, Event::Start(tag) if is_block(tag))
        || matches!(event, Event::End(TagEnd::Item) | Event::Rule);
    if closes {
        if frames.last().is_some_and(|frame| frame.tight)
            && let Some(Some(index)) = frames.pop().map(|frame| frame.opened)
            && let Some(listing) = listing
        {
            listing.ends[index as usize] = at;
        }
        return;
    }
    if matches!(event, Event::End(_)) || !frames.last().is_some_and(|frame| frame.item) {
        return;
    }
    let parent = frames.last().and_then(|frame| frame.opened);
    let index = (at <= limit).then(|| {
        opened.push(Opened {
            kind: MarkdownContainer::Paragraph,
            marker: at..at,
            leaf: Leaf::None,
            parent,
            number: None,
            loose: false,
            widths: Vec::new(),
        });
        if let Some(listing) = listing {
            listing.ends.push(usize::MAX);
        }
        (opened.len() - 1) as u32
    });
    frames.push(Frame {
        opened: index,
        children: 0,
        block: true,
        code: false,
        html: false,
        paragraph: true,
        table: false,
        item: false,
        tight: true,
    });
}

/// Counts the characters of each cell of the table `measuring` names into its widths: a cell's
/// width is its text and code characters and two more, from 8 to 56.
fn measure(event: &Event<'_>, measuring: &mut Option<(usize, usize, u32)>, opened: &mut [Opened]) {
    let Some((table, column, count)) = measuring else {
        return;
    };
    match event {
        Event::Start(Tag::TableHead | Tag::TableRow) => *column = 0,
        Event::Start(Tag::TableCell) => *count = 0,
        Event::Text(text) | Event::Code(text) => {
            *count += text.encode_utf16().count() as u32;
        }
        Event::End(TagEnd::TableCell) => {
            if let Some(table) = opened.get_mut(*table) {
                if table.widths.len() <= *column {
                    table.widths.resize(*column + 1, 8);
                }
                let width = (*count + 2).clamp(8, 56) as u8;
                table.widths[*column] = table.widths[*column].max(width);
            }
            *column += 1;
        }
        Event::End(TagEnd::Table) => *measuring = None,
        _ => {}
    }
}

/// Keeps the span `event` closes or is, and the inline HTML tags still open in a leaf.
fn inline_span(
    event: &Event<'_>,
    range: &Range<usize>,
    html_open: &mut Vec<(usize, String)>,
    spans: &mut Vec<Range<usize>>,
) {
    match event {
        Event::Start(tag) if !is_block(tag) => spans.push(range.clone()),
        Event::Code(_) => spans.push(range.clone()),
        Event::InlineHtml(html) => {
            let tag = html.trim();
            if let Some(closing) = tag.strip_prefix("</") {
                let name = tag_name(closing);
                if let Some(index) = html_open.iter().rposition(|(_, open)| *open == name) {
                    spans.push(html_open[index].0..range.end);
                    html_open.truncate(index);
                }
            } else if let Some(opening) = tag.strip_prefix('<')
                && !tag.ends_with("/>")
            {
                let name = tag_name(opening);
                if !name.is_empty() && !VOID_ELEMENTS.contains(&name.as_str()) {
                    html_open.push((range.start, name));
                }
            }
        }
        Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell) => {
            html_open.clear();
        }
        _ => {}
    }
}

/// The lowercase element name an HTML tag's text starts with, after its `<` or `</`.
fn tag_name(rest: &str) -> String {
    rest.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
        .next()
        .filter(|name| name.starts_with(|ch: char| ch.is_ascii_alphabetic()))
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Whether the top-level block being read follows an HTML block that began on the line after
/// the block before it. The parser lets such a block end a paragraph where the page's parser
/// may read the line as part of the paragraph and the HTML that follows as running on, so no
/// cut falls inside the next block, as none falls at its start.
fn after_interrupting_html(text: &str, blocks: &[Block]) -> bool {
    let [.., html, _] = blocks else {
        return false;
    };
    html.kind == BlockKind::Html && html.start > 0 && !after_empty_line(text, html.start)
}

/// Keeps `site` as the latest, and lists it.
fn offer(latest: &mut Option<Site>, listing: Option<&mut Listing>, site: Site) {
    *latest = Some(site);
    if let Some(listing) = listing {
        listing.sites.push(site);
    }
}

/// Each line start inside `range` of a code or HTML block's text, at or before `limit`, as a
/// site between two of its lines: the latest, or with `listing` each one.
fn line_sites(
    text: &str,
    range: &Range<usize>,
    (window, limit): (usize, usize),
    top: Option<u32>,
    (latest, listing): (&mut Option<Site>, Option<&mut Listing>),
) {
    if range.start > limit {
        return;
    }
    let end = range.end.min(limit);
    let site = |at: usize| {
        (at > window && at < range.end && at <= limit).then_some(Site {
            at,
            kind: SiteKind::Lines,
            top,
            before: 0,
        })
    };
    if let Some(listing) = listing {
        for (index, _) in text[range.start..end].match_indices(['\n', '\r']) {
            if let Some(found) = next_line(text, range.start + index).and_then(site)
                && listing.sites.last().is_none_or(|last| last.at != found.at)
            {
                listing.sites.push(found);
            }
        }
    }
    if let Some(index) = text[range.start..end].rfind(['\n', '\r'])
        && let Some(found) = next_line(text, range.start + index).and_then(site)
    {
        *latest = Some(found);
    }
}

fn is_block(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(..)
            | Tag::Item
            | Tag::FootnoteDefinition(_)
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::MetadataBlock(_)
    )
}

fn block_kind(text: &str, line: usize, tag: &Tag<'_>) -> BlockKind {
    match tag {
        Tag::Paragraph => BlockKind::Paragraph,
        Tag::HtmlBlock => BlockKind::Html,
        Tag::FootnoteDefinition(_) => BlockKind::Footnote,
        Tag::Table(_) => BlockKind::Table {
            leading_pipe: text[line..]
                .trim_start_matches([' ', '\t'])
                .starts_with('|'),
        },
        _ => BlockKind::Other,
    }
}

/// A definition as one line the browser puts ahead of a window that uses its label.
fn definition_line(label: &str, dest: &str, title: Option<&str>) -> String {
    let mut line = format!("[{}]: <", escape(label, &['[', ']']));
    line.push_str(&escape(dest, &['<', '>']));
    line.push('>');
    if let Some(title) = title {
        line.push_str(" \"");
        line.push_str(&escape(title, &['"']));
        line.push('"');
    }
    line
}

fn escape(text: &str, marks: &[char]) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\\' || marks.contains(&ch) {
            escaped.push('\\');
        }
        if ch == '\n' || ch == '\r' {
            escaped.push(' ');
        } else {
            escaped.push(ch);
        }
    }
    escaped
}
