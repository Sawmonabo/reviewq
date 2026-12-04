//! The text a window shows, read from the events of the parse that cut it, with where each
//! piece of it is written. Find matches this text, and the browser places a hit by its pieces.
//!
//! It follows the page's rule for displayed text (`projectionOf` in
//! `web/src/components/markdown/projection.ts`): the shown children of the root, a list, an item,
//! a quote and a table are joined by a line break, a row's shown cells by a tab; a code block
//! shows its text without its last line ending, a diagram nothing, an image its alt text or
//! "Attachment", a footnote call its number, and a footnote definition nothing in place.

use std::ops::Range;

use satteri_pulldown_cmark::{Event, Tag};

use super::super::{IMAGE_FALLBACK, MAX_PARSE_NODES, html, text};
use crate::markdown::is_mermaid;

/// The deepest nesting `html::project` reads, as the page's depth limit.
const MAX_HTML_DEPTH: usize = 128;

/// The text a window shows.
#[derive(Clone, Debug, Default)]
pub struct Displayed {
    pub text: String,
    /// The pieces of `text` read from the window's text, in order.
    pub runs: Vec<Run>,
    pub reading: Reading,
}

/// How a window's displayed text was read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Reading {
    /// From the parse's events, piece by piece.
    #[default]
    Events,
    /// By `html::project`, for raw HTML outside the tokenizer's tags: no pieces.
    Html,
    /// As written, since no projection read it.
    Written,
}

/// One piece of a window's displayed text: where it shows, in UTF-16 units, and where it is
/// written, in bytes from the window's start. An exact piece is its source text; another, such
/// as an entity or a footnote number, shows other text and stands for its whole source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Run {
    pub displayed: usize,
    pub source: usize,
    pub length: usize,
    pub exact: bool,
}

/// One event of a parse, kept for the projection.
pub(super) struct Token {
    at: Range<usize>,
    kind: TokenKind,
}

enum TokenKind {
    Open(Node),
    Close,
    Text(String),
    Html(String),
    Break,
    Footnote(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Node {
    /// A paragraph, a heading or a cell: its text in a row.
    Leaf,
    /// An inline span, such as a link or emphasis.
    Inline,
    /// The root's kind of container: a quote, a list, an item or a table.
    Lines,
    Row,
    Code {
        diagram: bool,
    },
    Image,
    /// A footnote definition or front matter: nothing in place.
    Hidden,
}

impl Token {
    /// The token for `event` at `at`, or `None` when it shows nothing.
    pub(super) fn of(event: &Event<'_>, at: Range<usize>) -> Option<Self> {
        let kind = match event {
            Event::Start(tag) => TokenKind::Open(match tag {
                Tag::Paragraph | Tag::Heading { .. } | Tag::TableCell | Tag::HtmlBlock => {
                    Node::Leaf
                }
                Tag::BlockQuote(_) | Tag::List(..) | Tag::Item | Tag::Table(_) => Node::Lines,
                Tag::TableHead | Tag::TableRow => Node::Row,
                Tag::CodeBlock(kind) => Node::Code {
                    diagram: is_mermaid(kind),
                },
                Tag::Image { .. } => Node::Image,
                Tag::FootnoteDefinition(_) | Tag::MetadataBlock(_) => Node::Hidden,
                _ => Node::Inline,
            }),
            Event::End(_) => TokenKind::Close,
            Event::Text(value)
            | Event::Code(value)
            | Event::InlineMath(value)
            | Event::DisplayMath(value) => TokenKind::Text(value.to_string()),
            Event::Html(value) | Event::InlineHtml(value) => TokenKind::Html(value.to_string()),
            Event::SoftBreak | Event::HardBreak => TokenKind::Break,
            Event::FootnoteReference(label) => TokenKind::Footnote(label.to_string()),
            _ => return None,
        };
        Some(Self { at, kind })
    }
}

/// A container being read: what it joins its shown children with, and the child open in it.
struct Frame {
    node: Node,
    kept: bool,
    /// Where its own text starts, so its first shown child takes no separator.
    start: Mark,
    /// Where the child open in it started, before its separator and after.
    child: Option<(Mark, Mark)>,
    /// Whether the open child is a run of text directly inside it, as in a tight list item.
    loose_text: bool,
}

#[derive(Clone, Copy)]
struct Mark {
    bytes: usize,
    utf16: usize,
    runs: usize,
}

#[derive(Default)]
struct Output {
    text: String,
    utf16: usize,
    runs: Vec<Run>,
}

impl Output {
    fn mark(&self) -> Mark {
        Mark {
            bytes: self.text.len(),
            utf16: self.utf16,
            runs: self.runs.len(),
        }
    }

    fn truncate(&mut self, mark: Mark) {
        self.text.truncate(mark.bytes);
        self.utf16 = mark.utf16;
        self.runs.truncate(mark.runs);
    }

    fn push(&mut self, value: &str, source: Option<(usize, bool)>) {
        let length = value.encode_utf16().count();
        if let Some((source, exact)) = source
            && length > 0
        {
            self.runs.push(Run {
                displayed: self.utf16,
                source,
                length,
                exact,
            });
        }
        self.text.push_str(value);
        self.utf16 += length;
    }

    /// Drops one line ending at the end, from the last piece too.
    fn drop_line_ending(&mut self, since: Mark) {
        if self.text.len() > since.bytes && self.text.ends_with('\n') {
            self.text.pop();
            self.utf16 -= 1;
            if let Some(run) = self.runs.last_mut()
                && run.displayed + run.length > self.utf16
            {
                run.length -= 1;
                if run.length == 0 {
                    self.runs.pop();
                }
            }
        }
    }
}

/// What a leaf token shows inside the window, and where it is written.
struct Piece {
    value: String,
    source: Option<(usize, bool)>,
}

/// The displayed text of the window `window` of `text`, a parse whose tokens are `tokens`. Its
/// footnote calls show the numbers in `footnotes`. `context` is the lines ahead of the window
/// that `text` starts with, which `html::project` reads again when the window holds raw HTML
/// outside the tokenizer's tags. `None` when no projection reads it.
pub(super) fn displayed(
    tokens: &[Token],
    text: &str,
    window: Range<usize>,
    context: &str,
    footnotes: &[(String, usize)],
) -> Option<Displayed> {
    match walk(tokens, text, &window, footnotes) {
        Some(output) => Some(Displayed {
            text: output.text,
            runs: output.runs,
            reading: Reading::Events,
        }),
        None => {
            let whole = html::project(
                &format!("{context}{}", &text[window]),
                MAX_HTML_DEPTH,
                MAX_PARSE_NODES,
            )?;
            let skip = if context.is_empty() {
                0
            } else {
                html::project(context, MAX_HTML_DEPTH, MAX_PARSE_NODES)
                    .filter(|shown| whole.starts_with(shown.as_str()))
                    .map_or(0, |shown| shown.len())
            };
            Some(Displayed {
                text: whole[skip..].trim_start_matches('\n').to_owned(),
                runs: Vec::new(),
                reading: Reading::Html,
            })
        }
    }
}

/// The window's text by the page's rule, or `None` when it holds raw HTML the tokenizer does
/// not read.
fn walk(
    tokens: &[Token],
    text: &str,
    window: &Range<usize>,
    footnotes: &[(String, usize)],
) -> Option<Output> {
    let mut output = Output::default();
    let mut frames = vec![Frame {
        node: Node::Lines,
        kept: true,
        start: output.mark(),
        child: None,
        loose_text: false,
    }];
    for token in tokens {
        let kept = frames.last().is_some_and(|frame| frame.kept);
        match &token.kind {
            TokenKind::Open(node) => {
                let node = *node;
                let shows = kept
                    && node != Node::Hidden
                    && token.at.start < window.end
                    && token.at.end > window.start;
                if shows && let Some(parent) = frames.last_mut() {
                    open_child(parent, &mut output, is_block(node));
                }
                frames.push(Frame {
                    node,
                    kept: shows,
                    start: output.mark(),
                    child: None,
                    loose_text: false,
                });
            }
            TokenKind::Close => {
                let Some(mut frame) = frames.pop() else {
                    continue;
                };
                if !frame.kept {
                    continue;
                }
                close_child(&mut frame, &mut output);
                match frame.node {
                    Node::Code { .. } => output.drop_line_ending(frame.start),
                    Node::Image if output.text.len() == frame.start.bytes => {
                        output.push(IMAGE_FALLBACK, Some((token.at.start, false)));
                    }
                    _ => {}
                }
                if let Some(parent) = frames.last_mut() {
                    end_child(parent, &mut output);
                }
            }
            leaf => {
                let Some(frame) = frames.last_mut() else {
                    continue;
                };
                if !kept || matches!(frame.node, Node::Code { diagram: true }) {
                    continue;
                }
                let Some(shown) = piece(leaf, token, text, window, footnotes)? else {
                    continue;
                };
                open_child(frame, &mut output, false);
                output.push(&shown.value, shown.source);
            }
        }
    }
    if let Some(root) = frames.first_mut() {
        close_child(root, &mut output);
    }
    Some(output)
}

/// What a leaf token shows inside the window: `Some(None)` when it shows nothing there, and
/// `None` for raw HTML the tokenizer does not read.
fn piece(
    kind: &TokenKind,
    token: &Token,
    text: &str,
    window: &Range<usize>,
    footnotes: &[(String, usize)],
) -> Option<Option<Piece>> {
    let at = &token.at;
    if at.end <= window.start || at.start >= window.end {
        return Some(None);
    }
    let starts = at.start >= window.start;
    let shown = |value: String, offset: usize, exact: bool| Piece {
        value,
        source: Some((offset - window.start, exact)),
    };
    Some(match kind {
        TokenKind::Text(value) => {
            let written = text.get(at.clone()).unwrap_or_default();
            match written.find(value.as_str()).filter(|_| !value.is_empty()) {
                Some(offset) => {
                    let start = (at.start + offset).max(window.start);
                    let end = (at.start + offset + value.len()).min(window.end);
                    (start < end).then(|| shown(text[start..end].to_owned(), start, true))
                }
                // A piece the parser rewrote, such as an entity, shows where it starts.
                None => starts.then(|| shown(value.clone(), at.start, false)),
            }
        }
        TokenKind::Html(value) => {
            if !starts {
                return Some(None);
            }
            Some(shown(text::html_text(value)?, at.start, false))
        }
        TokenKind::Break => starts.then(|| Piece {
            value: "\n".to_owned(),
            source: None,
        }),
        TokenKind::Footnote(label) => footnotes
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(label))
            .filter(|_| starts)
            .map(|(_, number)| shown(number.to_string(), at.start, false)),
        TokenKind::Open(_) | TokenKind::Close => None,
    })
}

fn is_block(node: Node) -> bool {
    !matches!(node, Node::Inline | Node::Image)
}

/// Opens a child of `frame`, a block or a run of text directly inside it, as in a tight list
/// item: a separator goes ahead of it when something already shows there.
fn open_child(frame: &mut Frame, output: &mut Output, block: bool) {
    let separator = match frame.node {
        Node::Lines => "\n",
        Node::Row => "\t",
        _ => return,
    };
    if !block && frame.loose_text {
        return;
    }
    close_child(frame, output);
    frame.loose_text = !block;
    let before = output.mark();
    if output.text.len() > frame.start.bytes {
        output.push(separator, None);
    }
    frame.child = Some((before, output.mark()));
}

/// Ends the block child open in `frame`.
fn end_child(frame: &mut Frame, output: &mut Output) {
    if !frame.loose_text {
        close_child(frame, output);
    }
}

/// Removes the open child's separator when the child showed nothing.
fn close_child(frame: &mut Frame, output: &mut Output) {
    if let Some((before, body)) = frame.child.take()
        && output.text.len() == body.bytes
    {
        output.truncate(before);
    }
}
