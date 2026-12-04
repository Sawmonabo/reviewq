//! One parse of a window's context lines and unsettled text: its top-level blocks, where a cut
//! may fall inside a block, and the labels and definitions it passes.

use std::ops::Range;

use satteri_pulldown_cmark::{
    Alignment, BrokenLink, CodeBlockKind, CowStr, Event, LinkType, Parser, Tag, TagEnd,
};

use super::projection::Token;
use super::rule::{line_start, next_line};
use super::state::Held;
use crate::markdown::REPORT_MARKDOWN;
use crate::markdown::is_mermaid;
use reviewq_protocol::api::markdown::MarkdownContainer;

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

/// A block or container opened before the cut limit, linked to the one it sits in.
pub(super) struct Opened {
    pub(super) kind: MarkdownContainer,
    /// The marker and the spaces after it as written, for a quote, a list item, a list (its
    /// first item's) or a footnote definition.
    pub(super) marker: Range<usize>,
    pub(super) leaf: Leaf,
    pub(super) parent: Option<u32>,
}

/// What a leaf block replays ahead of a later part of it.
pub(super) enum Leaf {
    None,
    Fence { indent: usize, fence: Range<usize> },
    Indented,
    Html(&'static str),
    Table(Vec<Alignment>),
}

/// Where a cut may fall inside a block, with the innermost block open there.
#[derive(Clone, Copy)]
pub(super) struct Site {
    pub(super) at: usize,
    pub(super) kind: SiteKind,
    pub(super) top: Option<u32>,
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
}

/// Parses `text`, whose window starts at byte `window`. Sites inside blocks are listed up to
/// `limit`, and a site between two lines of a paragraph only up to `paragraph_limit`, so every
/// inline span shorter than a window that crosses it closes inside this parse and is seen open.
/// No cut falls past `limit`, so the parse stops at the first top-level block that starts past
/// it, and lists no definition or label past it: every block before it still has a later one.
/// With `tokens`, it keeps the events a window's displayed text is read from.
pub(super) fn parse(
    text: &str,
    window: usize,
    (limit, paragraph_limit): (usize, usize),
    held: &Held,
    seen: usize,
    mut tokens: Option<&mut Vec<Token>>,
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
    };
    let mut frames: Vec<Frame> = Vec::new();
    let mut inline_open = 0_usize;
    let mut lines = Lines::default();
    for (event, range) in parser.into_offset_iter() {
        let range = range.start + skip..range.end + skip;
        if let Some(tokens) = tokens.as_deref_mut()
            && let Some(token) = Token::of(&event, range.clone())
        {
            tokens.push(token);
        }
        if range.start <= limit {
            parsed.at_limit = frames.iter().rev().find_map(|frame| frame.opened);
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
                    if between && line > window && line <= limit {
                        parsed.site = Some(Site {
                            at: line,
                            kind: if parent.table {
                                SiteKind::Lines
                            } else {
                                SiteKind::Children
                            },
                            top: parent.opened,
                        });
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
                let opened = (block && range.start <= limit)
                    .then(|| open(text, &tag, range.clone(), parent))
                    .flatten()
                    .map(|opened| {
                        parsed.opened.push(opened);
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
                line_sites(text, &range, (window, limit), top, &mut parsed.site);
            }
            Event::SoftBreak | Event::HardBreak
                if inline_open == 0
                    && frames
                        .iter()
                        .rev()
                        .find(|frame| frame.block)
                        .is_some_and(|frame| frame.paragraph) =>
            {
                if let Some(at) = next_line(text, range.start)
                    && at > window
                    && at <= paragraph_limit
                {
                    parsed.site = Some(Site {
                        at,
                        kind: SiteKind::Lines,
                        top: frames.iter().rev().find_map(|frame| frame.opened),
                    });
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

/// Each line start inside `range` of a code or HTML block's text, at or before `limit`, as a
/// site between two of its lines.
fn line_sites(
    text: &str,
    range: &Range<usize>,
    (window, limit): (usize, usize),
    top: Option<u32>,
    site: &mut Option<Site>,
) {
    if range.start > limit {
        return;
    }
    let end = range.end.min(limit);
    if let Some(index) = text[range.start..end].rfind(['\n', '\r'])
        && let Some(at) = next_line(text, range.start + index)
        && at > window
        && at < range.end
        && at <= limit
    {
        *site = Some(Site {
            at,
            kind: SiteKind::Lines,
            top,
        });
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

/// The container or leaf `tag` opens at `range`, with what replays it.
fn open(text: &str, tag: &Tag<'_>, range: Range<usize>, parent: Option<u32>) -> Option<Opened> {
    let at = range.start;
    let (kind, marker, leaf) = match tag {
        Tag::BlockQuote(_) => {
            let rest = &text[at..];
            let width = usize::from(rest.starts_with('>'))
                + usize::from(rest[1.min(rest.len())..].starts_with([' ', '\t']));
            (MarkdownContainer::Quote, at..at + width, Leaf::None)
        }
        Tag::List(..) => (MarkdownContainer::List, item_marker(text, at), Leaf::None),
        Tag::Item => (MarkdownContainer::Item, item_marker(text, at), Leaf::None),
        Tag::FootnoteDefinition(_) => {
            let end = text[at..].find("]:").map_or(at, |index| at + index + 2);
            let end = end + usize::from(text[end..].starts_with(' '));
            (MarkdownContainer::Footnote, at..end, Leaf::None)
        }
        Tag::Paragraph => (MarkdownContainer::Paragraph, at..at, Leaf::None),
        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => {
            let line = line_start(text, at);
            let spaces = text[at..].bytes().take_while(|byte| *byte == b' ').count();
            let start = at + spaces;
            let indent = if spaces > 0 {
                spaces
            } else {
                text[line..at]
                    .bytes()
                    .rev()
                    .take_while(|byte| *byte == b' ')
                    .count()
                    .min(3)
            };
            let fence = text.as_bytes().get(start).copied().unwrap_or(b'`');
            let length = text[start..]
                .bytes()
                .take_while(|byte| *byte == fence)
                .count();
            (
                MarkdownContainer::Code,
                at..at,
                Leaf::Fence {
                    indent,
                    fence: start..start + length.max(3).min(text.len() - start),
                },
            )
        }
        Tag::CodeBlock(CodeBlockKind::Indented) => {
            (MarkdownContainer::Code, at..at, Leaf::Indented)
        }
        Tag::HtmlBlock => (
            MarkdownContainer::Html,
            at..at,
            Leaf::Html(html_opener(&text[at..])),
        ),
        Tag::Table(alignments) => (
            MarkdownContainer::Table,
            at..at,
            Leaf::Table(alignments.clone()),
        ),
        _ => return None,
    };
    Some(Opened {
        kind,
        marker,
        leaf,
        parent,
    })
}

/// A list item's marker at `at` and the spaces after it, as written: those spaces set the
/// item's content column, unless there are five or more or nothing follows, when one does.
fn item_marker(text: &str, at: usize) -> Range<usize> {
    let rest = &text[at..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let width = if digits > 0 { digits + 1 } else { 1 };
    let after = &rest[width.min(rest.len())..];
    let spaces = after.bytes().take_while(|byte| *byte == b' ').count();
    let blank = after[spaces..].starts_with(['\n', '\r']) || after.len() == spaces;
    let spaces = if spaces >= 5 || blank { 1 } else { spaces };
    at..(at + width + spaces).min(text.len())
}

/// A bare opener of the HTML block kind that `line` starts.
fn html_opener(line: &str) -> &'static str {
    let line = line.trim_start_matches(' ');
    let lower = line
        .get(..10.min(line.len()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    for (prefix, opener) in [
        ("<pre", "<pre>"),
        ("<script", "<script>"),
        ("<style", "<style>"),
        ("<textarea", "<textarea>"),
        ("<!--", "<!--"),
        ("<?", "<?"),
        ("<![cdata[", "<![CDATA["),
    ] {
        if lower.starts_with(prefix) {
            return opener;
        }
    }
    if lower.starts_with("<!") {
        return "<!X";
    }
    "<div>"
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
