//! The search's scanned mode: a text past the reader's limits is matched in the text its windows
//! show, not as written. A request reads today's page of 512 KiB of text, resuming at the scan's
//! checkpoint before it, and carries each window's last displayed units into the next.
//!
//! A page's place is a window and a count: forward, the hits found while reading that window
//! from that count on, then the windows after it; in reverse, the hits found while reading it
//! before that count, then the windows before it. A hit across a cut is found while reading the
//! window it ends in.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::AtomicBool;

use reviewq_protocol::ids::ReportHash;
use reviewq_utils::wait;

use super::matches::Matches;
use super::scan::{BODY_STEP, MatchSource};
use super::{DocumentMatch, DocumentMatchMode, ScannedPlace, SearchHit, SearchPoint};
use crate::Error;
use crate::markdown::{Scan, WindowFind, WindowHit};
use crate::search::Literal;
use crate::transcripts::document::scan::STEP_BYTES;
use crate::transcripts::file::documents;

/// One page of a scanned search.
#[derive(Default)]
pub struct ScannedPage {
    /// Each hit with the window it was found in and its count there.
    pub hits: Vec<(WindowHit, (u64, u64))>,
    /// Where the next page starts.
    pub next: Option<(u64, u64)>,
    pub partial: bool,
}

/// What one page reads.
pub struct PageAsk<'a> {
    pub query: &'a Literal,
    pub at: Option<(u64, u64)>,
    pub reverse: bool,
    pub available: usize,
    /// The most bytes the scan may read to reach the page.
    pub budget: u64,
}

/// One page of hits of the text of `length` bytes that `read` reads, through the scan in
/// `entry`. When the scan does not reach the page within the budget, no hits and the same
/// place, so the next request goes on; the scan keeps its progress. `None` when the scan or a
/// projection panicked: the entry is dropped and the caller matches the text as written.
pub fn page(
    entry: &mut Option<Scan>,
    length: u64,
    read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ask: &PageAsk<'_>,
) -> Result<Option<ScannedPage>, Error> {
    if entry
        .as_ref()
        .is_some_and(|scan| scan.byte_length() != length)
    {
        *entry = None;
    }
    let scan = entry.get_or_insert_with(|| Scan::new(length));
    let found = catch_unwind(AssertUnwindSafe(|| {
        if ask.reverse {
            backward(scan, length, read, ask)
        } else {
            forward(scan, length, read, ask)
        }
    }));
    match found {
        Ok(page) => page.map(Some),
        Err(_) => {
            *entry = None;
            Ok(None)
        }
    }
}

fn forward(
    scan: &mut Scan,
    length: u64,
    read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ask: &PageAsk<'_>,
) -> Result<ScannedPage, Error> {
    let (from, skip) = ask.at.unwrap_or((0, 0));
    let target = from.saturating_add(BODY_STEP).min(length);
    if !scan.advance(target, &mut { ask.budget }, read)? {
        return Ok(ScannedPage {
            next: Some((from, skip)),
            ..ScannedPage::default()
        });
    }
    let mut page = ScannedPage::default();
    let mut find = WindowFind::new(ask.query);
    let mut last_end = from;
    scan.shown(
        from.saturating_sub(1)..target.max(from + 1),
        read,
        &mut |window| {
            if window.start < from {
                find.window(window.start, &window.displayed, window.joined, &mut |_| {
                    true
                });
                return true;
            }
            let mut index = 0;
            find.window(window.start, &window.displayed, window.joined, &mut |hit| {
                index += 1;
                if window.start == from && index <= skip {
                    return true;
                }
                if page.hits.len() == ask.available {
                    page.next = Some((window.start, index - 1));
                    return false;
                }
                page.hits.push((hit, (window.start, index - 1)));
                true
            });
            last_end = window.end;
            page.next.is_none()
        },
    )?;
    page.partial = find.partial;
    if page.next.is_none() && last_end < length {
        page.next = Some((last_end, 0));
    }
    Ok(page)
}

fn backward(
    scan: &mut Scan,
    length: u64,
    read: &mut impl FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ask: &PageAsk<'_>,
) -> Result<ScannedPage, Error> {
    let (high, limit) = ask.at.unwrap_or((length, u64::MAX));
    if !scan.advance(high, &mut { ask.budget }, read)? {
        return Ok(ScannedPage {
            next: ask.at.or(Some((high, limit))),
            ..ScannedPage::default()
        });
    }
    let low = high.saturating_sub(BODY_STEP);
    let mut find = WindowFind::new(ask.query);
    let mut hits = Vec::new();
    let mut first = None;
    scan.shown(low.saturating_sub(1)..high + 1, read, &mut |window| {
        if window.start < low && window.end <= low {
            find.window(window.start, &window.displayed, window.joined, &mut |_| {
                true
            });
            return true;
        }
        first.get_or_insert(window.start);
        let mut index = 0;
        find.window(window.start, &window.displayed, window.joined, &mut |hit| {
            if window.start < high || index < limit {
                hits.push((hit, (window.start, index)));
            }
            index += 1;
            true
        });
        window.start < high
    })?;
    let mut page = ScannedPage {
        partial: find.partial,
        ..ScannedPage::default()
    };
    let kept = hits.len().saturating_sub(ask.available);
    page.next = match (hits.get(kept), first) {
        (Some((_, place)), _) if kept > 0 => Some(*place),
        (_, Some(start)) if start > 0 => Some((start, 0)),
        _ => None,
    };
    page.hits = hits.split_off(kept);
    Ok(page)
}

/// Matches the body `matches` reads, a document past the reader's limits, by its windows'
/// displayed text, through the scan kept for its text. `false` when it could not, so the caller
/// matches it as written.
pub(super) fn search(
    matches: &mut Matches<'_>,
    reader: &MatchSource<'_, '_>,
) -> Result<bool, Error> {
    let cancel: &AtomicBool = reader.cancel;
    let claim = reader.waits.spend(|deadline| {
        reader.documents.claim_blocking(
            reader.owner.clone(),
            matches.reference.clone(),
            deadline,
            cancel,
        )
    })?;
    let mut slot = reader
        .waits
        .spend(|deadline| wait::blocking(claim.handle.clone().lock_owned(), deadline, cancel))?;
    let ask = PageAsk {
        query: matches.query,
        at: matches
            .point
            .window
            .map(|window| (window, matches.point.byte)),
        reverse: matches.reverse,
        available: matches.available,
        budget: STEP_BYTES,
    };
    let found = documents::with_text(
        &mut slot,
        reader.source,
        &matches.reference,
        cancel,
        |hash, length, read| {
            let entry = reader.documents.scan_entry(hash)?;
            let mut entry = reader
                .waits
                .spend(|deadline| wait::blocking(entry.lock_owned(), deadline, cancel))?;
            Ok(page(&mut entry, length, &mut &mut *read, &ask)?.map(|page| (hash.clone(), page)))
        },
    )?;
    let Some((hash, found)) = found else {
        matches.partial = true;
        return Ok(false);
    };
    matches.partial |= found.partial;
    for (hit, (window, index)) in found.hits {
        matches
            .hits
            .push_back(scanned_hit(matches, &hash, hit, (window, index)));
    }
    matches.next = found.next.map(|(window, byte)| SearchPoint {
        window: Some(window),
        byte,
        ..matches.point
    });
    Ok(true)
}

fn scanned_hit(
    matches: &Matches<'_>,
    hash: &ReportHash,
    hit: WindowHit,
    (window, index): (u64, u64),
) -> SearchHit {
    SearchHit {
        reference: matches.reference.clone(),
        point: SearchPoint {
            window: Some(window),
            byte: index,
            ..matches.point
        },
        tool_call: matches.body.tool_call.clone(),
        before: hit.before,
        matched: hit.matched,
        after: hit.after,
        output_offset: 0,
        output_bytes: matches.body.bytes,
        start_utf16: hit.displayed_start,
        end_utf16: hit.displayed_end,
        markdown: true,
        document: Some(DocumentMatch {
            hash: hash.clone(),
            byte_start: hit.window_start,
            mode: DocumentMatchMode::Scanned,
            scanned: Some(ScannedPlace {
                next_window_start: hit.next_window_start,
                source_start: hit.source_start,
                source_end: hit.source_end,
            }),
        }),
        ordinal: 0,
    }
}
