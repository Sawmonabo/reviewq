//! Windows of a transcript text past the reader's limits, cut by the scan the service keeps for
//! that text, around the byte the browser asks for.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use reviewq_protocol::api::markdown::MarkdownScan;
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{ReportHash, RunId, SessionKey};

use super::super::Transcripts;
use super::super::content::ContentReference;
use super::super::cursors::{Locator, parse};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::markdown::{MAX_WINDOW_JSON_BYTES, Scan};

/// The most bytes one step of a scan reads and cuts before it gives back what it holds, so a
/// person's read of the same text waits at most one step.
pub const STEP_BYTES: u64 = 8 * 1024 * 1024;
/// The most steps one ask runs; past them it answers how far the scan got, and the browser asks
/// again.
pub const MAX_STEPS: usize = 4;
/// Room in an answer for its definitions and its other fields.
const ANSWER_ROOM: usize = 64 * 1024 + 16 * 1024;

/// What a browser asks of a text's scan.
#[derive(Clone)]
pub struct ScanQuery {
    /// The text's hash, from the window route's first answer.
    pub expected: ReportHash,
    /// The byte whose window, and the one on each side, the answer holds.
    pub near: u64,
    /// How many of the text's definitions the browser holds already.
    pub definitions: usize,
}

impl Transcripts<'_> {
    /// Windows of the document a sealed content reference names, around `query.near`, from the
    /// scan the service keeps for that document.
    pub async fn document_scan(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        reference: &str,
        (near, sha256, definitions): (u64, &str, usize),
    ) -> Result<Snapshot<MarkdownScan>, Error> {
        let locator = Locator::decode(self.core, reference, &run, &session)?;
        let query = ScanQuery {
            expected: parse(sha256)?,
            near,
            definitions,
        };
        let selected = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let answer = match locator.source()? {
            ContentReference::File(reference) => {
                self.files()
                    .scan(selected.value.clone(), reference, query)
                    .await?
            }
            ContentReference::Live(reference) => {
                self.live()?
                    .ok_or(Error::Unavailable)?
                    .scan(selected.value.clone(), reference, query)
                    .await?
            }
        };
        if self.session(actor, run, session).await?.value != selected.value {
            return Err(Error::CursorExpired);
        }
        Ok(Snapshot {
            value: answer,
            cursor: selected.cursor,
        })
    }
}

/// One step of the scan in `entry` of a text of `byte_length` bytes with hash `hash`, read with
/// `read`: the answer once the scan has passed the asked byte, or `None` when the step ended
/// first. A panic inside the step drops the entry, so a half-written scan is never read, and is
/// a failed ask.
pub fn step(
    entry: &mut Option<Scan>,
    (hash, byte_length): (&ReportHash, u64),
    query: &ScanQuery,
    budget: u64,
    read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
) -> Result<Option<MarkdownScan>, Error> {
    if *hash != query.expected {
        return Err(Error::CursorExpired);
    }
    if entry
        .as_ref()
        .is_some_and(|scan| scan.byte_length() != byte_length)
    {
        *entry = None;
    }
    let scan = entry.get_or_insert_with(|| Scan::new(byte_length));
    let near = query.near.min(byte_length.saturating_sub(1));
    // The front's move and the read of the windows share the step's budget, so a step reads
    // at most `budget` bytes and one more piece; a read that runs out goes on at the next step.
    let mut budget = budget;
    let answer = catch_unwind(AssertUnwindSafe(|| {
        if !scan.advance(near, &mut budget, read)? {
            return Ok(None);
        }
        let Some(windows) =
            scan.windows(near, MAX_WINDOW_JSON_BYTES - ANSWER_ROOM, &mut budget, read)?
        else {
            return Ok(None);
        };
        Ok(Some(answer(scan, hash, windows, query.definitions)?))
    }));
    answer.unwrap_or_else(|_| {
        *entry = None;
        Err(Error::Unavailable)
    })
}

/// The answer of an ask whose steps all ended before the scan passed the asked byte: how far it
/// got, and no windows.
pub fn behind(scan: &Scan, hash: &ReportHash, definitions: usize) -> Result<MarkdownScan, Error> {
    answer(scan, hash, Vec::new(), definitions)
}

/// The windows around the asked byte of a whole text held in memory, cut from its first byte.
pub fn whole(text: &str, hash: &ReportHash, query: &ScanQuery) -> Result<MarkdownScan, Error> {
    let mut entry = None;
    let mut read = |range: Range<u64>| {
        text.as_bytes()
            .get(range.start as usize..range.end as usize)
            .map(<[u8]>::to_vec)
            .ok_or(Error::CursorExpired)
    };
    step(
        &mut entry,
        (hash, text.len() as u64),
        query,
        u64::MAX,
        &mut read,
    )?
    .ok_or(Error::Internal)
}

fn answer(
    scan: &Scan,
    hash: &ReportHash,
    windows: Vec<reviewq_protocol::api::markdown::MarkdownWindow>,
    from: usize,
) -> Result<MarkdownScan, Error> {
    let (definitions, held) = scan.definitions(from);
    Ok(MarkdownScan {
        sha256: hash.clone(),
        byte_length: count(scan.byte_length())?,
        scanned_to: count(scan.scanned_to())?,
        complete: scan.complete(),
        windows,
        definitions,
        definition_count: count(held as u64)?,
    })
}

fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}
