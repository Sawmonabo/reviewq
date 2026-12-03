//! The file side of the stored positions: the tool results a read keeps aside, one piece of
//! marks read back from a position, and the rows at stored offsets tested as today's walks
//! test them.

use std::collections::HashSet;
use std::io::{self, Read};
use std::sync::atomic::AtomicBool;

use reviewq_protocol::ids::InputId;

use super::position::{boundary, file_position, generation};
use super::reader::{Lines, READ_BUDGET, io_error, next_line};
use super::records::{ProvenCall, Record};
use super::{Cancel, FileSource, read};
use crate::Error;
use crate::providers::agents::transcript::ToolProof;
use crate::transcripts::page::VisiblePart;
use crate::transcripts::source::FilePosition;

/// The bytes of whole rows one piece reads, unless a single row is longer.
const PIECE_BYTES: u64 = 4 * 1024 * 1024;
/// The marks one piece keeps.
const PIECE_MARKS: usize = 1024;

/// The tool results a read kept aside because its walk stopped before their call, and the
/// call each result it shows answers.
#[derive(Default)]
pub struct Held {
    pub parts: Vec<HeldPart>,
    pub proven: Vec<ProvenCall>,
}

impl Held {
    /// Takes what the proof of one row kept aside and proved, for the row read at `position`.
    pub fn keep(
        &mut self,
        record: &mut Record,
        generation: &str,
        position: &FilePosition,
    ) -> Result<(), Error> {
        self.proven.append(&mut record.proven);
        for held in std::mem::take(&mut record.held) {
            let part = read::visible_parts(vec![held.part], generation, &record.id, position)?
                .pop()
                .ok_or(Error::Internal)?;
            self.parts.push(HeldPart {
                entry: position.offset,
                part,
                call: held.call,
                parent: held.parent,
                at: held.at,
            });
        }
        Ok(())
    }

    pub fn join(&mut self, other: Held) {
        self.parts.extend(other.parts);
        self.proven.extend(other.proven);
    }
}

/// A tool result kept aside: the start of its entry's row, its part, its call, the row that
/// holds the call, and where the walk back stopped; the call's row lies before `at`.
pub struct HeldPart {
    pub entry: u64,
    pub part: VisiblePart,
    pub call: InputId,
    pub parent: InputId,
    pub at: u64,
}

/// The call of a held result a full-output read names, for step 2.
pub struct HeldCall {
    pub parent: InputId,
    pub call: InputId,
    pub at: u64,
}

/// One held parent's question to the stored rows: the rows with its key in `range`, newest
/// first, and the calls its held results answer.
pub struct Ask {
    pub range: Covered,
    pub offsets: Vec<u64>,
    pub parent: InputId,
    pub calls: Vec<InputId>,
}

/// For one ask, the call each held result shows under, or `None` for one that stays hidden.
pub type Proved = Tested<Vec<Option<ProvenCall>>>;

/// What the test of stored rows gave.
pub enum Tested<T> {
    Found(T),
    /// Every row given was refused, so the next older rows are asked for.
    Refused,
    /// The file is no longer the one the rows were stored for.
    Changed,
}

/// What a stored position marks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mark {
    /// A row that holds a tool call, keyed by the row's ID.
    CallHolder = 1,
    /// A plan row, with an empty key.
    Plan = 2,
}

/// The marks of one row, as the agent's format reads them.
#[derive(Default)]
pub struct RowMarks {
    /// The row's ID, when the row holds a tool call.
    pub call_holder: Option<String>,
    pub plan: bool,
}

/// What a build reads back for: the rows with these IDs that hold a call, and any plan row.
#[derive(Clone, Default)]
pub struct Targets {
    pub parents: HashSet<String>,
    pub plan: bool,
}

impl Targets {
    /// Whether the build has passed every row it reads back for.
    pub fn passed(&self) -> bool {
        self.parents.is_empty() && !self.plan
    }
}

/// One piece read back: where it stopped and the marks of the rows it read.
pub struct Piece {
    /// The start of the last row read; every row from here to where the piece began is marked.
    pub low: u64,
    pub marks: Vec<(Mark, String, u64)>,
}

/// A stored byte span whose every row has its marks, and the check of its end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Covered {
    pub start: u64,
    pub end: u64,
    pub witness: [u8; 32],
}

impl Covered {
    /// Whether the file still holds the bytes the span was read from, as far as its end's
    /// witness shows.
    pub fn holds(&self, source: &FileSource) -> bool {
        let length = source.file.metadata().map_or(0, |metadata| metadata.len());
        self.end <= length
            && file_position(&source.file, self.end, self.end)
                .is_ok_and(|position| position.witness == self.witness)
    }
}

/// The bytes of one row as a format reads them for its marks, keeping the first error the
/// file gave. A format reads a row that is not JSON as a row with no mark, so only this tells a
/// row cut short by a failed read or a stop from one that marks nothing.
struct Checked<R> {
    inner: R,
    failed: Option<io::Error>,
}

impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buffer).inspect_err(|error| {
            if self.failed.is_none() {
                self.failed = Some(io::Error::from(error.kind()));
            }
        })
    }
}

/// Reads one piece back from `from`, never below `floor`: whole rows, at most 4 MiB of them
/// or 1,024 marks, and less once every target is passed. A longer row is a piece by itself;
/// it is scanned in 32 KiB blocks and its fields are streamed, so memory stays fixed.
pub fn scan(
    source: &FileSource,
    from: u64,
    floor: u64,
    targets: &mut Targets,
    cancel: &AtomicBool,
) -> Result<Piece, Error> {
    let mut lines = Lines::new(&source.file, cancel);
    let mut unlimited = u64::MAX;
    let mut low = from;
    let mut marks = Vec::new();
    while low > floor && from - low < PIECE_BYTES && marks.len() < PIECE_MARKS {
        Cancel::check(cancel)?;
        let start = lines.previous(low - 1, &mut unlimited)?.max(floor);
        let mut input = Checked {
            inner: lines.input(start, low),
            failed: None,
        };
        let row = source.format.marks(&mut input);
        if let Some(error) = input.failed {
            return Err(io_error(error));
        }
        if let Some(key) = row.call_holder {
            targets.parents.remove(&key);
            marks.push((Mark::CallHolder, key, start));
        }
        if row.plan {
            targets.plan = false;
            marks.push((Mark::Plan, String::new(), start));
        }
        low = start;
        if targets.passed() {
            break;
        }
    }
    Ok(Piece { low, marks })
}

/// The witness of a span that ends at `end`.
pub fn witness(source: &FileSource, end: u64) -> Result<[u8; 32], Error> {
    Ok(file_position(&source.file, end, end)?.witness)
}

/// Tests each ask's rows, newest first, as the parent of its held results, as the walk tests a
/// row it reaches: for each ask, the call each result shows under, or `None` for a result
/// that stays hidden.
pub fn prove(
    source: &FileSource,
    stored: &str,
    asks: &[Ask],
    cancel: &AtomicBool,
) -> Result<Vec<Proved>, Error> {
    let changed = generation(source)? != stored;
    let mut proof = source.format.tool_proof(&source.file, cancel);
    asks.iter()
        .map(|ask| {
            if changed || !ask.range.holds(source) {
                return Ok(Tested::Changed);
            }
            for &offset in &ask.offsets {
                Cancel::check(cancel)?;
                if let Some(shown) = prove_parent(
                    source,
                    proof.as_mut(),
                    &ask.range,
                    offset,
                    (&ask.parent, &ask.calls),
                    cancel,
                )? {
                    return Ok(Tested::Found(shown));
                }
            }
            Ok(Tested::Refused)
        })
        .collect()
}

/// Tests the row that starts at `offset` inside `range` as the parent of held results that
/// answer `calls`: `None` when it is not their parent.
fn prove_parent(
    source: &FileSource,
    proof: &mut dyn ToolProof,
    range: &Covered,
    offset: u64,
    (parent, calls): (&InputId, &[InputId]),
    cancel: &AtomicBool,
) -> Result<Option<Vec<Option<ProvenCall>>>, Error> {
    if !(range.start..range.end).contains(&offset) || !boundary(&source.file, offset)? {
        return Ok(None);
    }
    let mut budget = READ_BUDGET;
    let end = next_line(&source.file, offset, range.end, &mut budget, cancel)?;
    if end == offset {
        return Ok(None);
    }
    Ok(proof.prove_at(source, offset..end, parent, calls))
}
