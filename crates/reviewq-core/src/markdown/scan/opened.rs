//! The blocks a parse opens before the cut limit, and what replays each ahead of a later part
//! of it: a container's marker as written, a fence's indentation and markers, an HTML block's
//! bare opener, a table's alignments.

use std::ops::Range;

use satteri_pulldown_cmark::{Alignment, CodeBlockKind, Tag};

use super::rule::line_start;
use reviewq_protocol::api::markdown::MarkdownContainer;

/// A block or container opened before the cut limit, linked to the one it sits in.
pub(super) struct Opened {
    pub(super) kind: MarkdownContainer,
    /// The marker and the spaces after it as written, for a quote, a list item, a list (its
    /// first item's) or a footnote definition.
    pub(super) marker: Range<usize>,
    pub(super) leaf: Leaf,
    pub(super) parent: Option<u32>,
    /// For an ordered list its first number, and for an item of one the number it shows.
    pub(super) number: Option<u64>,
    /// For a list, whether this parse reads it loose.
    pub(super) loose: bool,
    /// For a table that starts in the window, its column widths over the window's rows, by
    /// the rule of a table page.
    pub(super) widths: Vec<u8>,
}

/// What a leaf block replays ahead of a later part of it.
pub(super) enum Leaf {
    None,
    Fence { indent: usize, fence: Range<usize> },
    Indented,
    Html(&'static str),
    Table(Vec<Alignment>),
}

/// The container or leaf `tag` opens at `range` inside the opened block `parent`, as child
/// `index` of its block, with what replays it.
pub(super) fn open(
    text: &str,
    tag: &Tag<'_>,
    range: Range<usize>,
    (opened, parent, index): (&[Opened], Option<u32>, usize),
) -> Option<Opened> {
    let at = range.start;
    let mut number = None;
    let mut loose = false;
    let (kind, marker, leaf) = match tag {
        Tag::BlockQuote(_) => {
            let rest = &text[at..];
            let width = usize::from(rest.starts_with('>'))
                + usize::from(rest[1.min(rest.len())..].starts_with([' ', '\t']));
            (MarkdownContainer::Quote, at..at + width, Leaf::None)
        }
        Tag::List(start, tight) => {
            number = *start;
            loose = !*tight;
            (MarkdownContainer::List, item_marker(text, at), Leaf::None)
        }
        Tag::Item => {
            number = parent
                .and_then(|parent| opened.get(parent as usize))
                .filter(|list| list.kind == MarkdownContainer::List)
                .and_then(|list| list.number)
                .map(|first| first + index as u64);
            (MarkdownContainer::Item, item_marker(text, at), Leaf::None)
        }
        Tag::FootnoteDefinition(_) => {
            let end = text[at..].find("]:").map_or(at, |index| at + index + 2);
            let end = end + usize::from(text[end..].starts_with(' '));
            (MarkdownContainer::Footnote, at..end, Leaf::None)
        }
        Tag::Paragraph => (MarkdownContainer::Paragraph, at..at, Leaf::None),
        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => {
            let start = at + text[at..].bytes().take_while(|byte| *byte == b' ').count();
            // The fence's indentation counts from the content column of the innermost
            // container, as the parser counts it once the containers' markers are read.
            let column = start - line_start(text, start);
            let indent = column
                .saturating_sub(content_column(text, opened, parent))
                .min(3);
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
        number,
        loose,
        widths: Vec::new(),
    })
}

/// The column where the content of the innermost quote, list item or footnote definition
/// around `parent` starts, on the line of its marker; 0 outside them.
fn content_column(text: &str, opened: &[Opened], mut parent: Option<u32>) -> usize {
    while let Some(container) = parent.and_then(|index| opened.get(index as usize)) {
        let line = line_start(text, container.marker.start);
        match container.kind {
            MarkdownContainer::Quote | MarkdownContainer::Item => {
                return container.marker.end - line;
            }
            MarkdownContainer::Footnote => return container.marker.start - line + 4,
            _ => parent = container.parent,
        }
    }
    0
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
