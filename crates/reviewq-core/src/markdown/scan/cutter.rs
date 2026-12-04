//! The streaming cutter: it reads a text in pieces, holds only the text since its last cut,
//! and cuts once a block has settled, inside a block longer than a window, or, when neither
//! falls within two windows, at a forced cut the reader checks.

use reviewq_protocol::api::markdown::MarkdownContainer;
use reviewq_utils::text::boundary_at_or_before;

use super::context::replay;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::events::{Parsed, SiteKind, parse};
use super::projection::{self, Displayed, Reading, Run, Token};
use super::rule::{self, line_start};
use super::state::{Checkpoint, Held};
use super::{Units, WINDOW_BYTES};

/// How much unsettled text one parse reads: two windows, so every cut falls within one window
/// of the last and a cut inside a paragraph falls a window before the parse's end. Each parse
/// reads exactly this much, whatever the pieces, so a scan resumed at a checkpoint cuts as the
/// first pass did.
const PARSE_BYTES: usize = 2 * WINDOW_BYTES;
/// A block start is settled once this many blocks, itself included, follow the cut.
const SETTLE_LAG_BLOCKS: usize = 2;
/// The page's nodes a window holds at most, by the estimate below.
const WINDOW_NODES: usize = 20_000;
/// The diagrams a window holds at most.
const WINDOW_DIAGRAMS: usize = 8;

/// One window the cutter found.
pub(crate) struct Cut {
    pub(crate) start: Units,
    pub(crate) end: Units,
    pub(crate) context: String,
    pub(crate) open: Vec<MarkdownContainer>,
    pub(crate) forced: bool,
    /// Whether a scan can start again here and cut as the first pass did: true at the start
    /// of each parse.
    pub(crate) resumable: bool,
    pub(crate) definitions_before: usize,
    pub(crate) footnotes_before: usize,
    /// Each footnote label the window calls or defines, with its number.
    pub(crate) footnotes: Vec<(String, usize)>,
    /// Each link definition's label the window holds.
    pub(crate) definitions: Vec<String>,
    /// The text the window shows, when the scan reads it.
    pub(crate) displayed: Option<Displayed>,
}

impl Cut {
    /// Where a scan may start again at this window.
    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            start: self.start,
            context: Some(self.context.clone()),
            open: self.open.clone(),
            forced: self.forced,
            definitions: self.definitions_before,
            footnotes: self.footnotes_before,
        }
    }
}

/// A scan's front: the unsettled text since the last cut and what is open there.
pub(crate) struct Scanner {
    front: Units,
    unsettled: String,
    context: String,
    open: Vec<MarkdownContainer>,
    forced: bool,
    definitions: usize,
    footnotes: usize,
    /// The events of each parse, kept when the scan reads each window's displayed text.
    tokens: Option<Vec<Token>>,
}

impl Scanner {
    pub(crate) fn new() -> Self {
        Self {
            front: Units::default(),
            unsettled: String::new(),
            context: String::new(),
            open: Vec::new(),
            forced: false,
            definitions: 0,
            footnotes: 0,
            tokens: None,
        }
    }

    /// The same scan, reading each window's displayed text as it cuts.
    pub(crate) fn projecting(mut self) -> Self {
        self.tokens = Some(Vec::new());
        self
    }

    /// A scan that starts again at `checkpoint`, or `None` when it cannot.
    pub(crate) fn resume(checkpoint: &Checkpoint) -> Option<Self> {
        Some(Self {
            front: checkpoint.start,
            unsettled: String::new(),
            context: checkpoint.context.clone()?,
            open: checkpoint.open.clone(),
            forced: checkpoint.forced,
            definitions: checkpoint.definitions,
            footnotes: checkpoint.footnotes,
            tokens: None,
        })
    }

    /// The byte where the last window ends.
    pub(crate) fn cut_to(&self) -> u64 {
        self.front.byte
    }

    /// The byte where the next piece starts.
    pub(crate) fn read_to(&self) -> u64 {
        self.front.byte + self.unsettled.len() as u64
    }

    /// Takes the next piece of the text, and gives each window it completes with its text.
    pub(crate) fn push(&mut self, piece: &str, held: &mut Held, found: &mut impl FnMut(Cut, &str)) {
        self.unsettled.push_str(piece);
        // A character is at most four bytes, so the parse's floor is always reached.
        while self.unsettled.len() >= PARSE_BYTES + 4 {
            self.step(false, held, found);
        }
    }

    /// Ends the text, and gives its last windows.
    pub(crate) fn finish(&mut self, held: &mut Held, found: &mut impl FnMut(Cut, &str)) {
        while !self.unsettled.is_empty() {
            self.step(true, held, found);
        }
    }

    fn step(&mut self, finished: bool, held: &mut Held, found: &mut impl FnMut(Cut, &str)) {
        let view = if finished {
            self.unsettled.len()
        } else {
            self.unsettled.floor_char_boundary(PARSE_BYTES)
        };
        let window = self.context.len();
        let mut text = String::with_capacity(window + view);
        text.push_str(&self.context);
        text.push_str(&self.unsettled[..view]);
        let limit = window + WINDOW_BYTES.min(view);
        let paragraph_limit = if finished {
            limit
        } else {
            text.len().saturating_sub(WINDOW_BYTES).min(limit)
        };
        let mut tokens = self.tokens.take();
        if let Some(tokens) = &mut tokens {
            tokens.clear();
        }
        let parsed = parse(
            &text,
            window,
            (limit, paragraph_limit),
            held,
            self.definitions,
            tokens.as_mut(),
        );
        let settled = if finished {
            parsed.blocks.len()
        } else {
            parsed.blocks.len().saturating_sub(SETTLE_LAG_BLOCKS - 1)
        };
        let (end, next) = if finished && view <= WINDOW_BYTES {
            (text.len(), Next::default())
        } else {
            choose(&text, (window, limit), &parsed, settled)
        };
        let mut from = window;
        for to in split(&text, (window, end), &parsed, settled)
            .into_iter()
            .chain([end])
        {
            let start = Start {
                context: std::mem::take(&mut self.context),
                open: std::mem::take(&mut self.open),
                forced: std::mem::take(&mut self.forced),
                resumable: from == window,
            };
            self.emit(
                (&text, from..to),
                (&parsed, tokens.as_deref()),
                start,
                held,
                found,
            );
            from = to;
        }
        self.tokens = tokens;
        self.context = next.context;
        self.open = next.open;
        self.forced = next.forced;
        self.unsettled.drain(..end - window);
    }

    /// Gives the window `range` of the parsed text `parsed_text`, and passes the definitions and
    /// labels it holds. With `tokens`, it reads the text the window shows.
    fn emit(
        &mut self,
        (parsed_text, range): (&str, std::ops::Range<usize>),
        (parsed, tokens): (&Parsed, Option<&[Token]>),
        start: Start,
        held: &mut Held,
        found: &mut impl FnMut(Cut, &str),
    ) {
        let mut cut = Cut {
            start: self.front,
            end: self.front,
            context: start.context,
            open: start.open,
            forced: start.forced,
            resumable: start.resumable,
            definitions_before: self.definitions,
            footnotes_before: self.footnotes,
            footnotes: Vec::new(),
            definitions: Vec::new(),
            displayed: None,
        };
        let text = &parsed_text[range.clone()];
        let passed = range.clone();
        // Each list is in the text's order, so the window's part of it is one run.
        let inside = |at: &usize| passed.contains(at);
        let from = |at: usize| at < passed.start;
        let definitions = &parsed.definitions[parsed
            .definitions
            .partition_point(|definition| from(definition.at))..];
        let footnotes = &parsed.footnotes[parsed
            .footnotes
            .partition_point(|footnote| from(footnote.at))..];
        let references = &parsed.references[parsed
            .references
            .partition_point(|reference| from(reference.at))..];
        for definition in definitions
            .iter()
            .take_while(|definition| inside(&definition.at))
        {
            held.pass_definition(
                &definition.label,
                (
                    definition.dest.clone(),
                    definition.title.clone(),
                    definition.markdown.clone(),
                ),
                &mut self.definitions,
            );
            cut.definitions.push(definition.label.clone());
        }
        for footnote in footnotes.iter().take_while(|footnote| inside(&footnote.at)) {
            if let Some(number) = held.pass_footnote(&footnote.label, &mut self.footnotes) {
                cut.footnotes.push((footnote.label.clone(), number));
            }
        }
        for reference in references
            .iter()
            .take_while(|reference| inside(&reference.at))
        {
            held.pass_reference(&reference.label);
        }
        if let Some(tokens) = tokens {
            cut.displayed = Some(shown(tokens, parsed_text, range, &cut));
        }
        cut.end.advance(text);
        self.front = cut.end;
        found(cut, text);
    }
}

/// What is open at a window's start.
struct Start {
    context: String,
    open: Vec<MarkdownContainer>,
    forced: bool,
    resumable: bool,
}

/// What is open at the next window's start.
#[derive(Default)]
struct Next {
    context: String,
    open: Vec<MarkdownContainer>,
    forced: bool,
}

/// The text the window `range` of `text` shows. A projection that panics, or that no reader
/// reads, leaves the window's text as written, with no pieces.
fn shown(tokens: &[Token], text: &str, range: std::ops::Range<usize>, cut: &Cut) -> Displayed {
    let written = &text[range.clone()];
    catch_unwind(AssertUnwindSafe(|| {
        projection::displayed(tokens, text, range, &cut.context, &cut.footnotes)
    }))
    .ok()
    .flatten()
    .unwrap_or_else(|| Displayed {
        text: written.to_owned(),
        runs: vec![Run {
            displayed: 0,
            source: 0,
            length: written.encode_utf16().count(),
            exact: true,
        }],
        reading: Reading::Written,
    })
}

/// The estimate of the page's nodes for a block of `events` parser events, as the report's
/// display index counts them: elements and whitespace from the conversion to HTML, literal
/// links GFM may add, and padding for a table's missing cells.
pub(crate) fn browser_nodes(events: usize, literal_markers: usize, missing_cells: usize) -> usize {
    2 + 4 * (events + literal_markers) + 2 * missing_cells
}

/// Where the last window of a parse that starts at byte `window` of `text` ends, at or before
/// `limit`, and what is open there. Blocks before `settled` are settled.
fn choose(
    text: &str,
    (window, limit): (usize, usize),
    parsed: &Parsed,
    settled: usize,
) -> (usize, Next) {
    let candidates = parsed.blocks[..settled.min(parsed.blocks.len())]
        .partition_point(|block| block.start <= limit);
    let allowed = (0..candidates)
        .rev()
        .find(|index| rule::allows(text, window, parsed, *index))
        .map(|index| parsed.blocks[index].start);
    if let Some(at) = allowed {
        return (at, Next::default());
    }
    // The block that holds the limit, when it is longer than a window or opened before this
    // window: the cut falls inside it, at its deepest open container.
    let holding = parsed
        .blocks
        .iter()
        .find(|block| block.start <= limit && block.end > limit);
    if let Some(block) = holding
        && (block.start <= window || block.end.min(text.len()) - block.start > WINDOW_BYTES)
    {
        if let Some(site) = parsed.site
            && site.at > window.max(block.start)
        {
            let (context, open) = replay(text, &parsed.opened, site.top, site.kind);
            return (
                site.at,
                Next {
                    context,
                    open,
                    forced: false,
                },
            );
        }
        let at = inline(text, window, limit);
        let (context, open) = replay(text, &parsed.opened, parsed.at_limit, SiteKind::InLine);
        return (
            at,
            Next {
                context,
                open,
                forced: false,
            },
        );
    }
    match rule::forced(text, window, limit, parsed, settled) {
        Some(at) => (
            at,
            Next {
                forced: true,
                ..Next::default()
            },
        ),
        None => (
            inline(text, window, limit),
            Next {
                forced: true,
                ..Next::default()
            },
        ),
    }
}

/// The cuts that split the parse's windows from `window` to `end` so each holds at most
/// `WINDOW_NODES` nodes and `WINDOW_DIAGRAMS` diagrams where an allowed cut lets it: each at the
/// latest allowed, settled top-level start that keeps its window inside both.
fn split(text: &str, (window, end): (usize, usize), parsed: &Parsed, settled: usize) -> Vec<usize> {
    let mut cuts = Vec::new();
    let mut start = window;
    let (mut nodes, mut diagrams) = (0, 0);
    let mut best: Option<(usize, usize, usize)> = None;
    for (index, block) in parsed.blocks.iter().enumerate() {
        if block.start >= end {
            break;
        }
        if block.start > start && index < settled && rule::allows(text, start, parsed, index) {
            if nodes > WINDOW_NODES || diagrams > WINDOW_DIAGRAMS {
                // Over budget already: cut at the latest start that kept the window inside
                // it, or here when none did.
                let (at, before_nodes, before_diagrams) =
                    best.unwrap_or((block.start, nodes, diagrams));
                cuts.push(at);
                start = at;
                nodes -= before_nodes;
                diagrams -= before_diagrams;
                best = None;
            }
            if block.start > start {
                best = Some((block.start, nodes, diagrams));
            }
        }
        nodes += block.nodes;
        diagrams += block.diagrams;
    }
    if (nodes > WINDOW_NODES || diagrams > WINDOW_DIAGRAMS)
        && let Some((at, ..)) = best
    {
        cuts.push(at);
    }
    cuts
}

/// A cut inside the line that holds `limit`, at or before it and after `window`: at a space or
/// a tab, else between two ASCII characters, else at the last character boundary. Never
/// between CR and LF, and never just before U+FEFF.
fn inline(text: &str, window: usize, limit: usize) -> usize {
    let line = line_start(text, limit).max(window);
    let held = &text[line..];
    let bytes = text.as_bytes();
    let fits = |at: usize| at > window && !text[at..].starts_with('\u{feff}');
    for at in (line + 1..=limit).rev() {
        if matches!(bytes.get(at), Some(b' ' | b'\t'))
            && boundary_at_or_before(held, at - line) == at - line
            && fits(at)
        {
            return at;
        }
    }
    for at in (line + 1..=limit.min(text.len() - 1)).rev() {
        if bytes[at - 1].is_ascii()
            && bytes[at].is_ascii()
            && !(bytes[at - 1] == b'\r' && bytes[at] == b'\n')
            && fits(at)
        {
            return at;
        }
    }
    let at = line + boundary_at_or_before(held, limit - line);
    if fits(at) {
        return at;
    }
    text.floor_char_boundary(limit)
        .max(text.ceil_char_boundary(window + 1))
}
