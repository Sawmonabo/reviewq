//! Short-lived layouts and sparse decoded-to-file offsets. The transcript file stays authoritative.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use reviewq_protocol::api::markdown::MarkdownScan;
use reviewq_protocol::ids::ReportHash;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::wait::{Place, Places, Turn};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit};
use tokio::time::Instant as Deadline;

use super::json_string::JsonString;
use super::{FileSource, read, records};
use crate::Error;
use crate::markdown::Scan;
use crate::providers::agents::identity::SessionTarget;
use crate::transcripts::content::FileContentRef;
use crate::transcripts::document::scan::{self as document_scan, ScanQuery};
use crate::transcripts::document::{Index, MAX_INDEX_BYTES, Query, SourcePages, Window};
use crate::transcripts::search::SourceObservation;
use crate::transcripts::search::scan;

#[cfg(test)]
mod tests;

const MAX_DOCUMENTS: usize = 3;
const RETENTION: Duration = Duration::from_secs(30);

pub struct Documents {
    active: Arc<Mutex<HashMap<Key, Slot>>>,
    /// The scans of documents past the reader's limits, one per text, keyed by the text's own
    /// hash so a document prepared again after its file grew keeps its scan. At most one per
    /// place: a scan ask holds its document's place, so a new text always finds one no ask
    /// holds to replace.
    scans: Mutex<HashMap<ReportHash, ScanSlot>>,
    /// One per document in use, shared by every caller of that document, so a caller that
    /// holds one always finds a free place or a document no one else is using.
    uses: Places,
    collect: AtomicBool,
}

impl Documents {
    /// The handle of a document. A caller of a document in use joins its place; a caller
    /// of any other document waits until `deadline` for a place when every document is in
    /// use, and joins the document if another caller claims it meanwhile.
    pub async fn claim(
        &self,
        target: SessionTarget,
        reference: FileContentRef,
        deadline: Deadline,
    ) -> Result<Claim, Error> {
        let key = (target, reference);
        let mut turn = self.uses.turn(deadline);
        loop {
            if let Some(claim) = self.slot(&key, &mut turn)? {
                return Ok(claim);
            }
            turn.wait().await?;
        }
    }

    /// The handle of a document like `claim`, for a search on a blocking thread: it waits its
    /// turn the same way and leaves once `stop` is set.
    pub fn claim_blocking(
        &self,
        target: SessionTarget,
        reference: FileContentRef,
        deadline: Deadline,
        stop: &AtomicBool,
    ) -> Result<Claim, Error> {
        let key = (target, reference);
        let mut turn = self.uses.turn(deadline);
        loop {
            if let Some(claim) = self.slot(&key, &mut turn)? {
                return Ok(claim);
            }
            turn.wait_blocking(stop)?;
        }
    }

    /// The handle of a document in use or with a place free now; `Busy` otherwise. The
    /// background search index skips a document then, leaving the places to callers.
    pub fn try_claim(
        &self,
        target: SessionTarget,
        reference: FileContentRef,
    ) -> Result<Claim, Error> {
        self.slot(
            &(target, reference),
            &mut self.uses.turn(tokio::time::Instant::now() + LONG),
        )?
        .ok_or(Error::Busy)
    }

    /// The scan entry of the text whose hash is `hash`: the one kept, or a new one in the
    /// place of one unused for `RETENTION`, else of the least recently used one no ask holds.
    pub fn scan_entry(&self, hash: &ReportHash) -> Result<ScanHandle, Error> {
        let mut scans = self.scans.lock().map_err(|_| Error::Internal)?;
        scans.retain(|_, slot| {
            slot.touched.elapsed() < RETENTION || Arc::strong_count(&slot.handle) > 1
        });
        if let Some(slot) = scans.get_mut(hash) {
            slot.touched = Instant::now();
            return Ok(slot.handle.clone());
        }
        if scans.len() >= MAX_DOCUMENTS {
            let oldest = scans
                .iter()
                .filter(|(_, slot)| Arc::strong_count(&slot.handle) == 1)
                .min_by_key(|(_, slot)| slot.touched)
                .map(|(hash, _)| hash.clone())
                .ok_or(Error::Busy)?;
            scans.remove(&oldest);
        }
        let handle = ScanHandle::default();
        scans.insert(
            hash.clone(),
            ScanSlot {
                touched: Instant::now(),
                handle: handle.clone(),
            },
        );
        Ok(handle)
    }

    /// The document's claim, or `None` when it needs a place `turn` does not have.
    fn slot(&self, key: &Key, turn: &mut Turn<'_>) -> Result<Option<Claim>, Error> {
        if !self.collect.swap(true, Ordering::Relaxed) {
            let owner = Arc::downgrade(&self.active);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(RETENTION / 3).await;
                    let Some(active) = owner.upgrade() else {
                        break;
                    };
                    if let Ok(mut active) = active.try_lock() {
                        active.retain(|_, slot| alive(slot));
                    }
                }
            });
        }
        let mut active = self.active.lock().map_err(|_| Error::Internal)?;
        active.retain(|_, slot| alive(slot));
        if let Some(slot) = active.get_mut(key) {
            let Some(place) = slot.place.upgrade().or_else(|| {
                let place = turn.take()?;
                slot.place = Arc::downgrade(&place);
                Some(place)
            }) else {
                return Ok(None);
            };
            slot.touched = Instant::now();
            return Ok(Some(Claim {
                handle: slot.handle.clone(),
                _place: place,
            }));
        }
        let Some(place) = turn.take() else {
            return Ok(None);
        };
        if active.len() >= MAX_DOCUMENTS {
            // The caller's place leaves at most `MAX_DOCUMENTS - 1` documents in use by others.
            let oldest = active
                .iter()
                .filter(|(_, slot)| slot.place.strong_count() == 0)
                .min_by_key(|(_, slot)| slot.touched)
                .map(|(key, _)| key.clone())
                .ok_or(Error::Internal)?;
            active.remove(&oldest);
        }
        let handle = Handle::default();
        active.insert(
            key.clone(),
            Slot {
                touched: Instant::now(),
                handle: handle.clone(),
                place: Arc::downgrade(&place),
            },
        );
        Ok(Some(Claim {
            handle,
            _place: place,
        }))
    }
}

impl Default for Documents {
    fn default() -> Self {
        Self {
            active: Arc::default(),
            scans: Mutex::default(),
            uses: Places::new(MAX_DOCUMENTS),
            collect: AtomicBool::default(),
        }
    }
}

type Key = (SessionTarget, FileContentRef);
type Handle = Arc<AsyncMutex<Option<Prepared>>>;
/// A text's scan behind its own lock, which a panic never poisons.
pub type ScanHandle = Arc<AsyncMutex<Option<Scan>>>;

/// A document's handle, with the document's place among `MAX_DOCUMENTS`. The handle is
/// declared first, so it is let go of before the place.
pub struct Claim {
    pub handle: Handle,
    _place: Place,
}

struct Slot {
    touched: Instant,
    handle: Handle,
    /// Held by every claim of the document; it is in use while its place is held.
    place: Weak<OwnedSemaphorePermit>,
}

struct ScanSlot {
    touched: Instant,
    handle: ScanHandle,
}

pub struct Prepared {
    observed: SourceObservation,
    fields: Vec<Field>,
    index: Index,
}

struct Field {
    start: u64,
    end: u64,
    string: JsonString,
}

pub fn read(
    slot: &mut Option<Prepared>,
    source: &FileSource,
    reference: &FileContentRef,
    query: Query,
    cancel: &AtomicBool,
) -> Result<Window, Error> {
    let prepared = prepared(slot, source, reference, cancel)?;
    let result = prepared
        .index
        .read(query, |bytes| read_bytes(prepared, source, bytes, cancel))?;
    scan::verify_observation(source, &prepared.observed)?;
    Ok(result)
}

/// One step of the scan in `entry` of the document `reference` names, at most
/// `document_scan::STEP_BYTES` long: the answer, or `None` when the step ended before the scan
/// passed the asked byte.
pub fn scan_step(
    (slot, entry): (&mut Option<Prepared>, &mut Option<Scan>),
    source: &FileSource,
    reference: &FileContentRef,
    query: &ScanQuery,
    cancel: &AtomicBool,
) -> Result<Option<MarkdownScan>, Error> {
    let prepared = prepared(slot, source, reference, cancel)?;
    let answer = document_scan::step(
        entry,
        (prepared.index.hash(), prepared.index.byte_length()),
        query,
        document_scan::STEP_BYTES,
        &mut |bytes| read_bytes(prepared, source, bytes, cancel),
    )?;
    scan::verify_observation(source, &prepared.observed)?;
    Ok(answer)
}

/// What `use_text` makes of the text of the document `reference` names, given its hash, its
/// length and a reader of its byte ranges.
pub fn with_text<T>(
    slot: &mut Option<Prepared>,
    source: &FileSource,
    reference: &FileContentRef,
    cancel: &AtomicBool,
    use_text: impl FnOnce(
        &ReportHash,
        u64,
        &mut dyn FnMut(Range<u64>) -> Result<Vec<u8>, Error>,
    ) -> Result<T, Error>,
) -> Result<T, Error> {
    let prepared = prepared(slot, source, reference, cancel)?;
    let answer = use_text(
        prepared.index.hash(),
        prepared.index.byte_length(),
        &mut |bytes| read_bytes(prepared, source, bytes, cancel),
    )?;
    scan::verify_observation(source, &prepared.observed)?;
    Ok(answer)
}

/// The answer of a scan ask whose steps ended before it passed the asked byte.
pub fn scan_behind(entry: &Option<Scan>, query: &ScanQuery) -> Result<MarkdownScan, Error> {
    let scan = entry.as_ref().ok_or(Error::Unavailable)?;
    document_scan::behind(scan, &query.expected, query.definitions)
}

/// The document `reference` names, prepared again when the file changed since.
fn prepared<'a>(
    slot: &'a mut Option<Prepared>,
    source: &FileSource,
    reference: &FileContentRef,
    cancel: &AtomicBool,
) -> Result<&'a Prepared, Error> {
    read::verify_content(source, reference)?;
    let metadata = source.file.metadata().map_err(|_| Error::Unavailable)?;
    let observed = scan::observed(source, &metadata, reference.position.high_water);
    if slot
        .as_ref()
        .is_none_or(|prepared| prepared.observed != observed)
    {
        *slot = Some(prepare(source, reference, observed.clone(), cancel)?);
    }
    slot.as_ref().ok_or(Error::Internal)
}

/// The decoded bytes `bytes` of a prepared document, read through its sparse points.
fn read_bytes(
    prepared: &Prepared,
    source: &FileSource,
    bytes: Range<u64>,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    let mut output = Vec::with_capacity((bytes.end - bytes.start) as usize);
    for field in prepared.fields[prepared
        .fields
        .partition_point(|field| field.end <= bytes.start)..]
        .iter()
        .take_while(|field| field.start < bytes.end)
    {
        let from = bytes.start.max(field.start) - field.start;
        let to = bytes.end.min(field.end) - field.start;
        field
            .string
            .read(&source.file, from, to, cancel, &mut |offset, text| {
                let low = from.saturating_sub(offset) as usize;
                let high = (to - offset).min(text.len() as u64) as usize;
                output
                    .extend_from_slice(text.as_bytes().get(low..high).ok_or(Error::CursorExpired)?);
                Ok(true)
            })?;
    }
    if output.len() as u64 != bytes.end - bytes.start {
        return Err(Error::CursorExpired);
    }
    Ok(output)
}

fn alive(slot: &Slot) -> bool {
    slot.touched.elapsed() < RETENTION || slot.place.strong_count() > 0
}

fn prepare(
    source: &FileSource,
    reference: &FileContentRef,
    observed: SourceObservation,
    cancel: &AtomicBool,
) -> Result<Prepared, Error> {
    let base = reference.position.offset;
    let (end, bytes, values) = read::document_source(source, reference, cancel)?;
    let mut decoded = None;
    if bytes <= MAX_INDEX_BYTES as u64 {
        decoded = Some(Vec::with_capacity(bytes as usize));
    }
    let mut hash = Sha256::new();
    let mut pages = SourcePages::for_bytes(bytes);
    let mut fields = Vec::with_capacity(values.len());
    let mut start = 0;
    for (length, span) in values {
        let range = file_span(base, end, span)?;
        let string = JsonString::prepare_with(&source.file, range, 0, length, cancel, |text| {
            hash.update(text.as_bytes());
            pages.push(text);
            if let Some(decoded) = decoded.as_mut() {
                decoded.extend_from_slice(text.as_bytes());
            }
        })?;
        let end = start + length;
        fields.push(Field { start, end, string });
        start = end;
    }
    if start != bytes {
        return Err(Error::CursorExpired);
    }
    scan::verify_observation(source, &observed)?;
    let hash = ReportHash::from_sha256(hash.finalize().into());
    let text = decoded
        .as_deref()
        .map(std::str::from_utf8)
        .transpose()
        .map_err(|_| Error::CursorExpired)?;
    let index = Index::new(hash, pages, text);
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Unavailable);
    }
    Ok(Prepared {
        observed,
        fields,
        index,
    })
}

fn file_span(base: u64, record_end: u64, value: records::StringSpan) -> Result<Range<u64>, Error> {
    let start = base
        .checked_add(value.span.start)
        .ok_or(Error::CursorExpired)?;
    let end = base
        .checked_add(value.span.end)
        .ok_or(Error::CursorExpired)?;
    if !value.string || start >= end || end > record_end {
        return Err(Error::CursorExpired);
    }
    Ok(start..end)
}
