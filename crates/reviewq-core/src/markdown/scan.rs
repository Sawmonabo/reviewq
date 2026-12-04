//! Markdown past the reader's limits, cut into windows as a stream. The service reads the text
//! in pieces and holds only the text since its last cut; the browser draws the windows near its
//! view with its own parser, and checks each cut as it draws.
//!
//! Nothing is stored: a scan keeps its front, its checkpoints and the definitions and labels it
//! passed in memory, each bounded whatever the text's size, and starts again from a checkpoint
//! to give the windows around any byte.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use reviewq_protocol::api::markdown::{
    MarkdownCuts, MarkdownDefinition, MarkdownDefinitionUse, MarkdownFootnote, MarkdownNextLine,
    MarkdownWindow,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::sync::Semaphore;

pub(crate) use cutter::browser_nodes;
pub use find::{WindowFind, WindowHit};
pub use projection::{Displayed, Reading, Run};
pub(crate) use rule::{Marker, context_sensitive_marker};

use crate::Error;
use cutter::{Cut, Scanner};
use state::{Checkpoints, Held};

mod context;
mod cutter;
mod events;
mod find;
mod projection;
mod rule;
mod state;

/// The most bytes a window holds.
pub const WINDOW_BYTES: usize = 60 * 1024;
/// The most bytes of a text read at once.
const PIECE_BYTES: u64 = 64 * 1024;
/// The windows an answer around one byte carries at most: the one that holds it and one on
/// each side.
const WINDOWS_AROUND: usize = 3;

/// Texts the browser posts are cut two at a time, each on a blocking thread.
static CUT_SLOTS: Semaphore = Semaphore::const_new(2);

/// A position in a text, in the three units its readers count.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Units {
    pub(crate) byte: u64,
    pub(crate) scalar: u64,
    pub(crate) utf16: u64,
}

impl Units {
    pub(crate) fn advance(&mut self, text: &str) {
        self.byte += text.len() as u64;
        for ch in text.chars() {
            self.scalar += 1;
            self.utf16 += ch.len_utf16() as u64;
        }
    }
}

/// The scan of one text: its front, the checkpoints at its cuts and what it passed.
pub struct Scan {
    front: Scanner,
    checkpoints: Checkpoints,
    held: Held,
    byte_length: u64,
    complete: bool,
}

impl Scan {
    pub fn new(byte_length: u64) -> Self {
        Self {
            front: Scanner::new(),
            checkpoints: Checkpoints::default(),
            held: Held::default(),
            byte_length,
            complete: false,
        }
    }

    pub fn byte_length(&self) -> u64 {
        self.byte_length
    }

    pub fn complete(&self) -> bool {
        self.complete
    }

    /// How far the scan has cut the text.
    pub fn scanned_to(&self) -> u64 {
        if self.complete {
            self.byte_length
        } else {
            self.front.cut_to()
        }
    }

    /// Moves the front on, reading at most `budget` bytes with `read`, until its last cut is
    /// past `byte` or the text ends. Whether it got there.
    pub fn advance(
        &mut self,
        byte: u64,
        budget: u64,
        read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<bool, Error> {
        let mut spent = 0;
        let mut pieces = Pieces::default();
        while !self.complete && self.front.cut_to() <= byte {
            if spent >= budget {
                return Ok(false);
            }
            let from = self.front.read_to() + pieces.carried();
            let to = (from + PIECE_BYTES).min(self.byte_length);
            let Self {
                front,
                checkpoints,
                held,
                ..
            } = self;
            if from >= self.byte_length {
                front.finish(held, &mut |cut, _| {
                    if cut.resumable {
                        checkpoints.push(cut.checkpoint());
                    }
                });
                self.complete = true;
                break;
            }
            let piece = pieces.decode(read(from..to)?, to == self.byte_length)?;
            spent += to - from;
            front.push(&piece, held, &mut |cut, _| {
                if cut.resumable {
                    checkpoints.push(cut.checkpoint());
                }
            });
        }
        Ok(true)
    }

    /// The windows around `byte` with their texts, read again from the checkpoint before it:
    /// the window that holds it, then the one above and the one below while together they
    /// stay under `json_budget` bytes of JSON text. The scan's front must be past `byte`.
    pub fn windows(
        &self,
        byte: u64,
        json_budget: usize,
        read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<Vec<MarkdownWindow>, Error> {
        let Some(checkpoint) = self.checkpoints.before(byte) else {
            return Ok(Vec::new());
        };
        let mut scanner = Scanner::resume(checkpoint).ok_or(Error::Internal)?;
        let mut held = self.held.clone();
        let mut found: Vec<(Cut, String)> = Vec::new();
        let mut pieces = Pieces::default();
        loop {
            let holding = found.iter().position(|(cut, _)| cut.end.byte > byte);
            if holding.is_some_and(|holding| found.len() >= holding + WINDOWS_AROUND) {
                break;
            }
            let from = scanner.read_to() + pieces.carried();
            if from >= self.byte_length {
                scanner.finish(&mut held, &mut |cut, text| {
                    keep(&mut found, byte, cut, text)
                });
                break;
            }
            let to = (from + PIECE_BYTES).min(self.byte_length);
            let piece = pieces.decode(read(from..to)?, to == self.byte_length)?;
            scanner.push(&piece, &mut held, &mut |cut, text| {
                keep(&mut found, byte, cut, text);
            });
        }
        let Some(holding) = found
            .iter()
            .position(|(cut, _)| cut.end.byte > byte)
            .or_else(|| found.len().checked_sub(1))
        else {
            return Ok(Vec::new());
        };
        let window = |index: usize| {
            let (cut, text) = &found[index];
            let next = found
                .get(index + 1)
                .map(|(cut, text)| (cut, Some(text.as_str())));
            project(&self.held, cut, Some(text), next)
        };
        let mut windows = vec![window(holding)?];
        let mut spent = window_json_bytes(&windows[0]);
        if holding + 1 < found.len() {
            let next = window(holding + 1)?;
            spent += window_json_bytes(&next);
            if spent <= json_budget {
                windows.push(next);
            }
        }
        if let Some(above) = holding.checked_sub(1) {
            let above = window(above)?;
            if spent + window_json_bytes(&above) <= json_budget {
                windows.insert(0, above);
            }
        }
        Ok(windows)
    }

    /// Each window that ends past `bytes.start` and starts before `bytes.end`, with the text it
    /// shows, read again from the checkpoint before. `each` answers whether to go on. The
    /// scan's front must be past `bytes.end`, or the text complete.
    pub fn shown(
        &self,
        bytes: Range<u64>,
        read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
        each: &mut impl FnMut(ShownWindow) -> bool,
    ) -> Result<(), Error> {
        let Some(checkpoint) = self.checkpoints.before(bytes.start) else {
            return Ok(());
        };
        let mut scanner = Scanner::resume(checkpoint)
            .ok_or(Error::Internal)?
            .projecting();
        let mut held = self.held.clone();
        let mut pieces = Pieces::default();
        let mut going = true;
        let mut take = |cut: Cut, going: &mut bool| {
            if !*going || cut.end.byte <= bytes.start {
                return;
            }
            if cut.start.byte >= bytes.end {
                *going = false;
                return;
            }
            let inline = !cut.context.is_empty() && !cut.context.ends_with(['\n', '\r']);
            *going = each(ShownWindow {
                start: cut.start.byte,
                end: cut.end.byte,
                joined: if inline { "" } else { "\n" },
                displayed: cut.displayed.unwrap_or_default(),
            });
        };
        while going {
            let from = scanner.read_to() + pieces.carried();
            if from >= self.byte_length {
                scanner.finish(&mut held, &mut |cut, _| take(cut, &mut going));
                break;
            }
            let to = (from + PIECE_BYTES).min(self.byte_length);
            let piece = pieces.decode(read(from..to)?, to == self.byte_length)?;
            scanner.push(&piece, &mut held, &mut |cut, _| take(cut, &mut going));
        }
        Ok(())
    }

    /// The definitions passed from `from` on, and how many the scan holds.
    pub fn definitions(&self, from: usize) -> (Vec<MarkdownDefinition>, usize) {
        definitions(&self.held, from)
    }
}

/// A window with the text it shows, and what the reader shows across the cut at its start: a
/// line break, or nothing for a cut inside a line.
pub struct ShownWindow {
    pub start: u64,
    pub end: u64,
    pub joined: &'static str,
    pub displayed: Displayed,
}

/// A text read in byte ranges, decoded with any character split at a range's end carried to
/// the next.
#[derive(Default)]
struct Pieces {
    carry: Vec<u8>,
}

impl Pieces {
    fn carried(&self) -> u64 {
        self.carry.len() as u64
    }

    fn decode(&mut self, bytes: Vec<u8>, last: bool) -> Result<String, Error> {
        let mut bytes = if self.carry.is_empty() {
            bytes
        } else {
            let mut joined = std::mem::take(&mut self.carry);
            joined.extend_from_slice(&bytes);
            joined
        };
        match std::str::from_utf8(&bytes) {
            Ok(_) => {}
            Err(error) if !last && error.error_len().is_none() => {
                self.carry = bytes.split_off(error.valid_up_to());
            }
            Err(_) => return Err(Error::CursorExpired),
        }
        String::from_utf8(bytes).map_err(|_| Error::CursorExpired)
    }
}

/// A text cut as it is read in pieces, for a reader that keeps nothing between asks: each
/// window, without its text, comes with its text once the window after it is found.
pub struct Cutting {
    held: Held,
    scanner: Scanner,
    last: Option<(Cut, String)>,
}

impl Cutting {
    pub fn new() -> Self {
        Self {
            held: Held::default(),
            scanner: Scanner::new(),
            last: None,
        }
    }

    /// Takes the next piece of the text, and gives each window it completes with its text.
    pub fn push(
        &mut self,
        piece: &str,
        each: &mut impl FnMut(MarkdownWindow, String) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut found = Vec::new();
        self.scanner.push(piece, &mut self.held, &mut |cut, text| {
            found.push((cut, text.to_owned()));
        });
        self.give(found, each)
    }

    /// Ends the text, gives its last windows, and answers the definitions it passed.
    pub fn finish(
        &mut self,
        each: &mut impl FnMut(MarkdownWindow, String) -> Result<(), Error>,
    ) -> Result<Vec<MarkdownDefinition>, Error> {
        let mut found = Vec::new();
        self.scanner.finish(&mut self.held, &mut |cut, text| {
            found.push((cut, text.to_owned()));
        });
        self.give(found, each)?;
        if let Some((cut, text)) = self.last.take() {
            each(project(&self.held, &cut, None, None)?, text)?;
        }
        Ok(definitions(&self.held, 0).0)
    }

    /// Whether a reference to `label` was passed; once the text ends, anywhere in it.
    pub fn referenced(&self, label: &str) -> bool {
        self.held.referenced(label)
    }

    fn give(
        &mut self,
        found: Vec<(Cut, String)>,
        each: &mut impl FnMut(MarkdownWindow, String) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for (cut, text) in found {
            if let Some((before, before_text)) = self.last.take() {
                let line = first_line(&text);
                let mut window = project(&self.held, &before, None, Some((&cut, Some(line))))?;
                if let Some(next_line) = &mut window.next_line {
                    next_line.text = None;
                }
                each(window, before_text)?;
            }
            self.last = Some((cut, text));
        }
        Ok(())
    }
}

impl Default for Cutting {
    fn default() -> Self {
        Self::new()
    }
}

/// Every window of a text the browser holds and posted, as UTF-8, without the text. A panic
/// while cutting is a failed ask.
pub async fn cut_posted(body: Vec<u8>) -> Result<MarkdownCuts, Error> {
    let text = String::from_utf8(body).map_err(|_| Error::InvalidRequest)?;
    let permit =
        reviewq_utils::wait::permit_until(&CUT_SLOTS, tokio::time::Instant::now() + LONG).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        catch_unwind(AssertUnwindSafe(|| cut_text(&text))).unwrap_or(Err(Error::Unavailable))
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// Every window of `text`, a text the browser holds, without the text.
fn cut_text(text: &str) -> Result<MarkdownCuts, Error> {
    let mut held = Held::default();
    let mut scanner = Scanner::new();
    let mut found = Vec::new();
    let mut from = 0;
    while from < text.len() {
        let to = text.floor_char_boundary((from + PIECE_BYTES as usize).min(text.len()));
        let to = if to <= from {
            text.ceil_char_boundary(from + 1)
        } else {
            to
        };
        scanner.push(&text[from..to], &mut held, &mut |cut, line| {
            found.push((cut, first_line(line).to_owned()));
        });
        from = to;
    }
    scanner.finish(&mut held, &mut |cut, line| {
        found.push((cut, first_line(line).to_owned()));
    });
    let mut windows = Vec::with_capacity(found.len());
    for (index, (cut, _)) in found.iter().enumerate() {
        let next = found.get(index + 1).map(|(cut, line)| (cut, line.as_str()));
        let mut window = project(&held, cut, None, next.map(|(cut, line)| (cut, Some(line))))?;
        if let Some(next_line) = &mut window.next_line {
            next_line.text = None;
        }
        windows.push(window);
    }
    Ok(MarkdownCuts {
        windows,
        definitions: definitions(&held, 0).0,
    })
}

/// Keeps `cut` and its text, and drops each window above the one above `byte`'s.
fn keep(found: &mut Vec<(Cut, String)>, byte: u64, cut: Cut, text: &str) {
    found.push((cut, text.to_owned()));
    while found.len() > 1 && found[1].0.end.byte <= byte {
        found.remove(0);
    }
}

/// The text a window's first line holds, up to and with its line ending.
fn first_line(text: &str) -> &str {
    rule::next_line(text, 0).map_or(text, |end| &text[..end])
}

fn project(
    held: &Held,
    cut: &Cut,
    text: Option<&str>,
    next: Option<(&Cut, Option<&str>)>,
) -> Result<MarkdownWindow, Error> {
    let next_line = next
        .map(|(next, line)| {
            let line = line.map(first_line);
            let mut end = next.start;
            end.advance(line.unwrap_or_default());
            Ok::<_, Error>(MarkdownNextLine {
                byte_end: count(end.byte)?,
                utf16_end: count(end.utf16)?,
                context: next.context.clone(),
                text: line.map(str::to_owned),
            })
        })
        .transpose()?;
    Ok(MarkdownWindow {
        byte_start: count(cut.start.byte)?,
        scalar_start: count(cut.start.scalar)?,
        utf16_start: count(cut.start.utf16)?,
        byte_end: count(cut.end.byte)?,
        utf16_end: count(cut.end.utf16)?,
        context: cut.context.clone(),
        open: cut.open.clone(),
        forced: cut.forced,
        footnotes_before: count(cut.footnotes_before as u64)?,
        footnotes: cut
            .footnotes
            .iter()
            .map(|(label, number)| {
                Ok(MarkdownFootnote {
                    label: label.clone(),
                    number: count(*number as u64)?,
                })
            })
            .collect::<Result<_, Error>>()?,
        definitions: cut
            .definitions
            .iter()
            .map(|label| MarkdownDefinitionUse {
                label: label.clone(),
                referenced: held.referenced(label),
            })
            .collect(),
        next_line,
        text: text.map(str::to_owned),
    })
}

fn definitions(held: &Held, from: usize) -> (Vec<MarkdownDefinition>, usize) {
    (
        held.definitions_from(from)
            .map(|(label, markdown)| MarkdownDefinition {
                label: label.to_owned(),
                markdown: markdown.to_owned(),
            })
            .collect(),
        held.definition_count(),
    )
}

/// About the bytes `window` takes in a JSON answer.
fn window_json_bytes(window: &MarkdownWindow) -> usize {
    let text = |value: &str| crate::markdown::json_text_bytes(value);
    512 + text(window.text.as_deref().unwrap_or_default())
        + text(&window.context)
        + window.next_line.as_ref().map_or(0, |line| {
            text(&line.context) + text(line.text.as_deref().unwrap_or_default())
        })
        + window
            .footnotes
            .iter()
            .map(|footnote| 64 + text(&footnote.label))
            .sum::<usize>()
        + window
            .definitions
            .iter()
            .map(|definition| 64 + text(&definition.label))
            .sum::<usize>()
}

fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}
