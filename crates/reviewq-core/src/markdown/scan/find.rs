//! Find in the displayed text of a text's windows, one window after another. The last displayed
//! units of each window are carried into the next, so a phrase across a cut is found once, in
//! the window it starts in.

use super::projection::{Displayed, Reading, Run};
use crate::search::{FoldedText, Literal};

/// The characters of excerpt kept on each side of a hit.
const EXCERPT_CHARS: usize = 32;
/// The longest hit kept; a longer one marks the search partial.
const MAX_MATCHED_BYTES: usize = 1024;

/// One hit in a text's windows. `displayed_start` counts UTF-16 units of displayed text in the
/// window at `window_start`; `displayed_end` counts in the window at `next_window_start` when
/// the hit crosses into it, else in the same window. Source bytes count from the text's start,
/// and are absent where the window's text has no pieces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowHit {
    pub window_start: u64,
    pub displayed_start: u64,
    pub next_window_start: Option<u64>,
    pub displayed_end: u64,
    pub matched: String,
    pub source_start: Option<u64>,
    pub source_end: Option<u64>,
    pub before: String,
    pub after: String,
}

/// The tail of the window before, carried into the next.
struct Carry {
    window_start: u64,
    /// Where the tail starts in its window's displayed text, in UTF-16 units.
    utf16: usize,
    text: String,
    runs: Vec<Run>,
}

/// A find through consecutive windows of one text.
pub struct WindowFind<'a> {
    query: &'a Literal,
    carry: Option<Carry>,
    /// Whether a window was matched as written, or a hit was too long to keep.
    pub partial: bool,
}

impl<'a> WindowFind<'a> {
    pub fn new(query: &'a Literal) -> Self {
        Self {
            query,
            carry: None,
            partial: false,
        }
    }

    /// Matches the window at `start` that shows `displayed`, with the tail of the window before
    /// when it adjoins. `joined` is the separator the reader shows across the cut: a line break,
    /// or nothing for a cut inside a line. Each hit goes to `hit`, in order; it answers whether
    /// to go on.
    pub fn window(
        &mut self,
        start: u64,
        displayed: &Displayed,
        joined: &str,
        hit: &mut impl FnMut(WindowHit) -> bool,
    ) {
        self.partial |= displayed.reading == Reading::Written;
        let carry = self.carry.take();
        let head = carry
            .as_ref()
            .map_or(0, |carry| carry.text.len() + joined.len());
        let mut combined = String::with_capacity(head + displayed.text.len());
        if let Some(carry) = &carry {
            combined.push_str(&carry.text);
            combined.push_str(joined);
        }
        combined.push_str(&displayed.text);
        let head_utf16 = combined[..head].encode_utf16().count();
        let folded = FoldedText::new(&combined);
        for span in folded.occurrences(self.query) {
            if span.end.byte <= head {
                continue;
            }
            let matched = &combined[span.start.byte..span.end.byte];
            if matched.len() > MAX_MATCHED_BYTES {
                self.partial = true;
                continue;
            }
            let end_utf16 = span.end.utf16 - head_utf16;
            let found = match &carry {
                Some(carry) if span.start.byte < head => {
                    let from = span.start.byte.min(carry.text.len());
                    let in_tail = carry.text[..from].encode_utf16().count();
                    WindowHit {
                        window_start: carry.window_start,
                        displayed_start: (carry.utf16 + in_tail) as u64,
                        next_window_start: Some(start),
                        displayed_end: end_utf16 as u64,
                        matched: matched.to_owned(),
                        source_start: source(
                            carry.window_start,
                            &carry.text,
                            &carry.runs,
                            (carry.utf16, in_tail),
                        ),
                        source_end: source(start, &displayed.text, &displayed.runs, (0, end_utf16)),
                        before: String::new(),
                        after: String::new(),
                    }
                }
                _ => {
                    let from = span.start.utf16 - head_utf16;
                    WindowHit {
                        window_start: start,
                        displayed_start: from as u64,
                        next_window_start: None,
                        displayed_end: end_utf16 as u64,
                        matched: matched.to_owned(),
                        source_start: source(start, &displayed.text, &displayed.runs, (0, from)),
                        source_end: source(start, &displayed.text, &displayed.runs, (0, end_utf16)),
                        before: String::new(),
                        after: String::new(),
                    }
                }
            };
            let before = &combined[..span.start.byte];
            let from = before
                .char_indices()
                .rev()
                .nth(EXCERPT_CHARS - 1)
                .map_or(0, |(at, _)| at);
            let found = WindowHit {
                before: before[from..].to_owned(),
                after: combined[span.end.byte..]
                    .chars()
                    .take(EXCERPT_CHARS)
                    .collect(),
                ..found
            };
            if !hit(found) {
                return;
            }
        }
        let tail = FoldedText::new(&displayed.text).settled_prefix(self.query.folded().len());
        self.carry = Some(Carry {
            window_start: start,
            utf16: tail.utf16,
            text: displayed.text[tail.byte..].to_owned(),
            runs: runs_from(&displayed.text, &displayed.runs, tail.utf16),
        });
    }

    /// Forgets the window before, for a window that does not adjoin it.
    pub fn break_edge(&mut self) {
        self.carry = None;
    }
}

/// The source byte of the displayed UTF-16 offset `at` past `base` in a window at `window`
/// whose displayed text from `base` on is `text`, by its pieces: inside an exact piece, the
/// byte it is written at; inside another, the piece's start.
fn source(window: u64, text: &str, runs: &[Run], (base, at): (usize, usize)) -> Option<u64> {
    let point = base + at;
    let run = runs
        .iter()
        .rev()
        .find(|run| run.displayed <= point && point <= run.displayed + run.length)?;
    if !run.exact {
        return Some(window + run.source as u64);
    }
    let shown = utf16_slice(text, run.displayed.checked_sub(base)?, at)?;
    Some(window + (run.source + shown.len()) as u64)
}

/// The pieces of `runs` from UTF-16 offset `from` of `text` on, an exact piece that starts
/// before it cut to start there.
fn runs_from(text: &str, runs: &[Run], from: usize) -> Vec<Run> {
    runs.iter()
        .filter(|run| run.displayed + run.length > from)
        .map(|run| {
            if run.displayed >= from || !run.exact {
                return Run {
                    displayed: run.displayed.max(from),
                    length: run.length - from.saturating_sub(run.displayed),
                    ..*run
                };
            }
            let skipped = utf16_slice(text, run.displayed, from).map_or(0, str::len);
            Run {
                displayed: from,
                source: run.source + skipped,
                length: run.length - (from - run.displayed),
                exact: true,
            }
        })
        .collect()
}

/// The part of `text` from UTF-16 offset `from` to `to`.
fn utf16_slice(text: &str, from: usize, to: usize) -> Option<&str> {
    let mut units = 0;
    let mut start = None;
    for (at, ch) in text.char_indices() {
        if units == from {
            start = Some(at);
        }
        if units == to {
            return Some(&text[start?..at]);
        }
        units += ch.len_utf16();
    }
    if units == from {
        start = Some(text.len());
    }
    (units == to).then(|| &text[start.unwrap_or(text.len())..])
}
