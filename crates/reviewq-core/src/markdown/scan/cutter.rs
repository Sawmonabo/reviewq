//! The streaming cutter: it reads a text in pieces, holds only the text since its last cut,
//! and cuts once a block has settled, inside a block longer than a window, or, when neither
//! falls within two windows, at a forced cut the reader checks.

use reviewq_protocol::api::markdown::MarkdownContainer;
use reviewq_utils::text::boundary_at_or_before;

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::context::{chain, replay};

use super::events::{Parsed, Site, SiteKind, parse};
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
    /// The byte where each block of `open` starts.
    pub(crate) starts: Vec<u64>,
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
            context: self.context.as_str().into(),
            open: self.open.clone(),
            starts: self.starts.clone(),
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
    starts: Vec<u64>,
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
            starts: Vec::new(),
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

    /// A scan that starts again at `checkpoint`.
    pub(crate) fn resume(checkpoint: &Checkpoint) -> Self {
        Self {
            front: checkpoint.start,
            unsettled: String::new(),
            context: checkpoint.context.to_string(),
            open: checkpoint.open.clone(),
            starts: checkpoint.starts.clone(),
            forced: checkpoint.forced,
            definitions: checkpoint.definitions,
            footnotes: checkpoint.footnotes,
            tokens: None,
        }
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
            (tokens.as_mut(), None),
        );
        // The byte where opened block `index` starts: past the context lines from the window's
        // own bytes, inside them from the blocks open at the window's start, by depth.
        let front = self.front.byte;
        let starts = std::mem::take(&mut self.starts);
        let start_of = |index: u32| {
            let opened = &parsed.opened[index as usize];
            if opened.marker.start >= window {
                return front + (opened.marker.start - window) as u64;
            }
            let depth = chain(&parsed.opened, Some(index)).len() - 1;
            starts.get(depth).copied().unwrap_or(front)
        };
        learn(&parsed, (window, &starts), &start_of, held);
        self.starts = starts.clone();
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
                starts: std::mem::take(&mut self.starts),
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
        self.starts = next.chain.iter().map(|index| start_of(*index)).collect();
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
            starts: start.starts,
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
    starts: Vec<u64>,
    forced: bool,
    resumable: bool,
}

/// What is open at the next window's start.
#[derive(Default)]
struct Next {
    context: String,
    open: Vec<MarkdownContainer>,
    /// The indexes of the opened blocks of `open`.
    chain: Vec<u32>,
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

/// Learns the late facts a parse shows: each list it reads loose, each table that starts in the
/// window with its widths, and a paragraph of the context lines that turned into a heading.
fn learn(
    parsed: &Parsed,
    (window, starts): (usize, &[u64]),
    start_of: &impl Fn(u32) -> u64,
    held: &mut Held,
) {
    for (index, opened) in parsed.opened.iter().enumerate() {
        if opened.kind == MarkdownContainer::List && opened.loose {
            held.learn(start_of(index as u32), |fact| fact.loose = true);
        }
        if opened.kind == MarkdownContainer::Table
            && opened.marker.start >= window
            && !opened.widths.is_empty()
        {
            held.learn(start_of(index as u32), |fact| {
                if fact.widths.is_empty() {
                    fact.widths.clone_from(&opened.widths);
                }
            });
        }
    }
    if let Some(level) = parsed.setext
        && let Some(start) = starts.last()
    {
        held.learn(*start, |fact| fact.heading_level = Some(level));
    }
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
        let site = parsed
            .site
            .filter(|site| site.at > window.max(block.start))
            .unwrap_or_else(|| Site {
                at: inline(text, window, limit, &inside_spans(&parsed.spans)),
                kind: SiteKind::InLine,
                top: parsed.at_limit,
                before: 0,
            });
        // Context lines past their bound are dropped, and the cut is checked as a forced one.
        let (context, open, chain, forced) = match replay(text, &parsed.opened, &site) {
            Some((context, open)) => (context, open, chain(&parsed.opened, site.top), false),
            None => (String::new(), Vec::new(), Vec::new(), true),
        };
        return (
            site.at,
            Next {
                context,
                open,
                chain,
                forced,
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
            inline(text, window, limit, &inside_spans(&parsed.spans)),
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

/// The bytes inside each inline span no longer than a window, merged and in order: a cut
/// inside a line never falls there.
pub(super) fn inside_spans(spans: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut inside = spans
        .iter()
        .filter(|span| span.len() <= WINDOW_BYTES && span.len() > 1)
        .map(|span| span.start + 1..span.end)
        .collect::<Vec<_>>();
    inside.sort_by_key(|span| span.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(inside.len());
    for span in inside {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// Whether byte `at` falls inside one of the merged spans `inside`.
fn within(inside: &[Range<usize>], at: usize) -> bool {
    inside
        .get(inside.partition_point(|span| span.end <= at))
        .is_some_and(|span| span.start <= at)
}

/// Whether a cut inside the line that starts at `line` may fall at byte `at`: a space or a tab
/// that is a whole cluster, outside every inline span no longer than a window.
pub(super) fn spaced(text: &str, line: usize, at: usize, inside: &[Range<usize>]) -> bool {
    matches!(text.as_bytes().get(at), Some(b' ' | b'\t'))
        && boundary_at_or_before(&text[line..], at - line) == at - line
        && !within(inside, at)
}

/// A cut inside the line that holds `limit`, at or before it and after `window`: at a space or
/// a tab, else between two ASCII characters, each outside the spans `inside`, else at the last
/// character boundary. Never between CR and LF, and never just before U+FEFF.
fn inline(text: &str, window: usize, limit: usize, inside: &[Range<usize>]) -> usize {
    let line = line_start(text, limit).max(window);
    let held = &text[line..];
    let bytes = text.as_bytes();
    let fits = |at: usize| at > window && !text[at..].starts_with('\u{feff}');
    for at in (line + 1..=limit).rev() {
        if spaced(text, line, at, inside) && fits(at) {
            return at;
        }
    }
    for at in (line + 1..=limit.min(text.len() - 1)).rev() {
        if bytes[at - 1].is_ascii()
            && bytes[at].is_ascii()
            && !(bytes[at - 1] == b'\r' && bytes[at] == b'\n')
            && !within(inside, at)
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
