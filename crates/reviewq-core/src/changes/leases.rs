//! The patch bodies a connection keeps between reads: the selected file of each recent page in
//! a lease, each file-index page with the small bodies it read, and private scratch files for
//! bodies too large for memory. Each list is short, expires after a while unused, and keeps
//! what a reader still holds.

use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::slot_cache::{Slot, SlotCache, claim};
use reviewq_utils::wait::{Place, Places, Turn};
use tokio::sync::{Mutex, OnceCell, Semaphore};

pub(super) use scratch::{MAX_FILE_BYTES, ScratchFile, ScratchKey};

use super::content::{PatchBytes, PatchContent};
use super::files::{PatchFile, PatchFileSelection, PatchPagePreview, previewable};
use super::flights::Flights;
use super::revision::{SourcePage, ordinal};
use super::source::{PatchSourceTarget, PatchSourceWindow, SourceIndex, SourceRead};
use crate::Error;
use crate::providers::git_hosting::MrIdentity;

mod scratch;

#[cfg(test)]
mod tests;

const MAX_LEASES: usize = 4;
const MAX_SOURCE_READS: usize = 12;
const INACTIVITY: Duration = Duration::from_secs(30);
pub(super) const MEMORY_LIMIT: usize = 2 * 1024 * 1024;

/// The patch leases and file-index pages of one connection. An index page's place is held by
/// the callers building it or waiting for it, so it is in use while its place is held; a built
/// page needs no place, and dropping it from the list never affects a caller already reading
/// it.
#[derive(Clone)]
pub(super) struct Leases {
    pub(super) data_dir: PathBuf,
    entries: Arc<Mutex<Leased>>,
    scans: Arc<Mutex<Indexed>>,
    pub(super) flights: Flights,
    pub(super) source_reads: Arc<Semaphore>,
    /// One per file-index page being built, so a caller holding one always finds a page to
    /// reuse.
    scan_uses: Arc<Places>,
}

impl Leases {
    pub(super) fn new(data_dir: PathBuf) -> Self {
        let entries: Arc<Mutex<Leased>> = Arc::new(Mutex::new(SlotCache::new(MAX_LEASES)));
        let scans: Arc<Mutex<Indexed>> = Arc::new(Mutex::new(SlotCache::new(MAX_LEASES)));
        let expiry = Arc::downgrade(&entries);
        let scan_expiry = Arc::downgrade(&scans);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let Some(entries) = expiry.upgrade() else {
                    break;
                };
                entries
                    .lock()
                    .await
                    .retain(|entry| entry.extra.elapsed() < INACTIVITY || in_use(entry));
                if let Some(scans) = scan_expiry.upgrade() {
                    scans.lock().await.retain(|scan| {
                        scan.extra.elapsed() < INACTIVITY || scan.place.strong_count() > 0
                    });
                }
            }
        });
        Self {
            data_dir,
            entries,
            scans,
            flights: Flights::default(),
            source_reads: Arc::new(Semaphore::new(MAX_SOURCE_READS)),
            scan_uses: Arc::new(Places::new(MAX_LEASES)),
        }
    }

    pub(super) fn refetch_only(&self) -> Self {
        // A leased fallback shares in-flight provider reads but has no strong
        // reference back to the entries that own it.
        Self {
            data_dir: self.data_dir.clone(),
            entries: Arc::new(Mutex::new(SlotCache::new(MAX_LEASES))),
            scans: Arc::new(Mutex::new(SlotCache::new(MAX_LEASES))),
            flights: self.flights.clone(),
            source_reads: self.source_reads.clone(),
            scan_uses: Arc::new(Places::new(MAX_LEASES)),
        }
    }

    pub(super) async fn discard_stale(&self, key: &Key, etag: &str) {
        let stale = |file: &PatchFile| {
            file.id == key.file && file.metrics.as_ref().is_some_and(|data| data.etag == etag)
        };
        self.entries.lock().await.remove_where(|entry| {
            entry.key == *key && entry.value.get().is_some_and(|patch| stale(&patch.file))
        });
        self.scans.lock().await.remove_where(|scan| {
            scan.key.source == key.source
                && scan.key.revision == key.revision
                && scan
                    .value
                    .get()
                    .is_some_and(|indexed| indexed.page.items.iter().any(stale))
        });
    }

    /// The slot of one file-index page. A built page answers at once, and a caller of a page
    /// being built joins its builders' place; only a caller that starts a page waits for one
    /// of `MAX_LEASES` places when every place is building a page, and joins the page if
    /// another caller starts it meanwhile. Keep the place while using the slot.
    pub(super) async fn index(
        &self,
        key: IndexKey,
    ) -> Result<(Option<Place>, Arc<IndexSlot>), Error> {
        let mut turn = self.scan_uses.turn(tokio::time::Instant::now() + LONG);
        loop {
            if let Some(found) = self.index_slot(&key, &mut turn).await? {
                return Ok(found);
            }
            turn.wait().await?;
        }
    }

    /// The page's slot and place, or `None` when it needs a place `turn` does not have.
    async fn index_slot(
        &self,
        key: &IndexKey,
        turn: &mut Turn<'_>,
    ) -> Result<Option<(Option<Place>, Arc<IndexSlot>)>, Error> {
        let mut scans = self.scans.lock().await;
        // The caller checks the current Git host refs before every lookup. Retain only
        // bounded, fully verified pages under their original request identity.
        scans.retain(|scan| {
            scan.place.strong_count() > 0
                || (scan.value.initialized()
                    && scan.extra.elapsed() < INACTIVITY
                    && (scan.key.source != key.source || scan.key.revision == key.revision))
        });
        if let Some(scan) = scans.find(key) {
            scan.extra = Instant::now();
            // A page its builders left before it was built is built again by this caller.
            let place = claim(scan, turn);
            return Ok(place.map(|place| (place, scan.value.clone())));
        }
        let Some(place) = turn.take() else {
            return Ok(None);
        };
        // The caller's place leaves at most `MAX_LEASES - 1` pages being built by others.
        if scans.is_full() && !scans.evict_first(|scan| scan.place.strong_count() == 0) {
            return Err(Error::Internal);
        }
        let slot = scans.push(key.clone(), Arc::downgrade(&place), Instant::now());
        Ok(Some((Some(place), slot)))
    }

    // An index page already verified the neighboring bytes against the same refs.
    pub(super) async fn indexed_patch(&self, key: &Key) -> Option<PatchBytes> {
        let scans = self.scans.lock().await;
        for scan in scans.iter().rev().filter(|scan| {
            scan.key.source == key.source
                && scan.key.revision == key.revision
                && scan.extra.elapsed() < INACTIVITY
        }) {
            let Some(index) = scan.value.get() else {
                continue;
            };
            for (ordinal, body) in &index.small {
                let file = &index.page.items[*ordinal];
                if file.id == key.file {
                    return Some(PatchBytes {
                        revision: index.page.revision.clone(),
                        file: file.clone(),
                        body: body.clone(),
                    });
                }
            }
        }
        None
    }

    pub(super) async fn leased_patch(&self, key: &Key) -> Option<PatchBytes> {
        let mut entries = self.entries.lock().await;
        let lease = entries.iter_mut().find(|entry| {
            entry.key == *key && (entry.extra.elapsed() < INACTIVITY || in_use(entry))
        })?;
        let patch = lease.value.get()?.clone();
        if !patch.body.retained() {
            return None;
        }
        lease.extra = Instant::now();
        Some(patch)
    }

    pub(super) async fn slot(&self, key: Key) -> Result<PatchCell, Error> {
        let mut entries = self.entries.lock().await;
        entries.retain(|entry| {
            in_use(entry)
                || (entry.extra.elapsed() < INACTIVITY
                    && (entry.key.source != key.source || entry.key.revision == key.revision))
        });
        if let Some(entry) = entries.find(&key) {
            entry.extra = Instant::now();
            return Ok(entry.value.clone());
        }
        if entries.is_full() && !entries.evict_first(|entry| !in_use(entry)) {
            return Err(Error::Busy);
        }
        Ok(entries.push(key, Weak::new(), Instant::now()))
    }

    pub(super) async fn prepare(
        &self,
        source: &MrIdentity,
        revision: &str,
        preferred: Option<u32>,
    ) {
        let mut entries = self.entries.lock().await;
        entries.retain(|entry| {
            in_use(entry)
                || (entry.extra.elapsed() < INACTIVITY
                    && (entry.key.source != *source || entry.key.revision == revision))
        });
        if entries.is_full()
            && entries.iter().all(|entry| {
                entry.key.source != *source
                    || entry.key.revision != revision
                    || ordinal(&entry.key.file) != preferred
            })
        {
            entries.evict_first(|entry| !in_use(entry));
        }
    }
}

#[derive(Eq, PartialEq)]
pub(super) struct Key {
    pub source: MrIdentity,
    pub revision: String,
    pub file: String,
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct IndexKey {
    pub source: MrIdentity,
    pub revision: String,
    pub offset: (u32, u16),
    pub preferred: Option<PatchFileSelection>,
}

type PatchCell = Arc<OnceCell<PatchBytes>>;
/// A leased patch: its body, built once, and when it was last used.
type Lease = Slot<Key, PatchBytes, Instant>;

pub(super) struct IndexedPage {
    pub page: SourcePage<PatchFile>,
    pub small: Vec<(usize, Arc<Body>)>,
    pub selected: Option<(usize, Weak<Body>)>,
}

impl IndexedPage {
    pub(super) fn for_reader(
        &self,
        preview: Option<PatchPagePreview>,
    ) -> Result<SourcePage<PatchFile>, Error> {
        let mut page = self.page.clone();
        let Some(preview) = preview else {
            return Ok(page);
        };
        if matches!(preview, PatchPagePreview::Selected) {
            if let Some((index, body)) = &self.selected
                && let Some(body) = body.upgrade()
                && let Some(bytes) = body.memory()
            {
                page.items[*index].preview = Some(
                    std::str::from_utf8(bytes)
                        .map_err(|_| Error::Unavailable)?
                        .to_owned(),
                );
            }
            return Ok(page);
        };
        // Use only bytes from this verified scan. Preparing adjacent files never performs I/O.
        let mut available = 64 * 1024;
        let len = page.items.len();
        for (index, body) in &self.small {
            let distance = match preview {
                PatchPagePreview::Selected => unreachable!("already returned the selected preview"),
                PatchPagePreview::Start => *index,
                PatchPagePreview::End => len - 1 - index,
            };
            let file = &mut page.items[*index];
            if distance >= 3 || !file.metrics.as_ref().is_some_and(previewable) {
                continue;
            }
            if let Some(bytes) = body.memory()
                && !bytes.is_empty()
                && bytes.len() <= available
            {
                let value = std::str::from_utf8(bytes).map_err(|_| Error::Unavailable)?;
                file.preview = Some(value.to_owned());
                available -= bytes.len();
            }
        }
        Ok(page)
    }
}

type IndexSlot = OnceCell<IndexedPage>;
/// The file-index pages, each with when it was last used.
type Indexed = SlotCache<IndexKey, IndexedPage, Instant>;
/// The patch leases.
type Leased = SlotCache<Key, PatchBytes, Instant>;

pub(super) struct Body {
    storage: Storage,
    index: OnceLock<Arc<SourceIndex>>,
}

impl Body {
    pub(super) fn new(storage: Storage, index: Option<SourceIndex>) -> Self {
        Self {
            storage,
            index: index.map_or_else(OnceLock::new, |value| OnceLock::from(Arc::new(value))),
        }
    }

    pub(super) fn memory(&self) -> Option<&Vec<u8>> {
        match &self.storage {
            Storage::Memory(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub(super) fn is_window(&self) -> bool {
        matches!(self.storage, Storage::Window { .. })
    }

    pub(super) fn index(&self) -> Option<&Arc<SourceIndex>> {
        self.index.get()
    }
}

impl PatchContent for Body {
    fn retained(&self) -> bool {
        !self.is_window()
    }

    fn covers(&self, offset: usize, length: usize) -> bool {
        match &self.storage {
            Storage::Memory(bytes) => length <= bytes.len().saturating_sub(offset),
            Storage::File(_) => true,
            Storage::Window { start, bytes } => offset
                .checked_sub(*start)
                .is_some_and(|offset| offset <= bytes.len() && length <= bytes.len() - offset),
        }
    }

    fn read(&self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        Box::pin(async move {
            match &self.storage {
                Storage::Memory(bytes) => {
                    let end = offset.checked_add(length).ok_or(Error::Internal)?;
                    bytes
                        .get(offset..end)
                        .map(<[u8]>::to_vec)
                        .ok_or(Error::Internal)
                }
                Storage::File(owner) => {
                    let file = owner.clone();
                    tokio::task::spawn_blocking(move || {
                        let mut bytes = vec![0; length];
                        file.file
                            .read_exact_at(&mut bytes, offset as u64)
                            .map_err(|_| Error::Unavailable)?;
                        Ok(bytes)
                    })
                    .await
                    .map_err(|_| Error::Unavailable)?
                }
                Storage::Window { start, bytes } => {
                    let first = offset.checked_sub(*start).ok_or(Error::Internal)?;
                    let end = first.checked_add(length).ok_or(Error::Internal)?;
                    bytes
                        .get(first..end)
                        .map(<[u8]>::to_vec)
                        .ok_or(Error::Internal)
                }
            }
        })
    }

    fn source_window(
        &self,
        target: PatchSourceTarget,
    ) -> BoxFuture<'_, Result<PatchSourceWindow, Error>> {
        Box::pin(async move {
            let index = match self.memory() {
                Some(bytes) => self
                    .index
                    .get_or_init(|| Arc::new(SourceIndex::memory(bytes))),
                None => self.index.get().ok_or(Error::Internal)?,
            };
            let mut reader = self;
            index.window(&mut reader, target).await
        })
    }
}

impl SourceRead for &Body {
    fn read(&mut self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        PatchContent::read(*self, offset, length)
    }
}

pub(super) enum Storage {
    Memory(Vec<u8>),
    File(Arc<ScratchFile>),
    Window { start: usize, bytes: Vec<u8> },
}

/// Whether a reader still holds the lease's cell or its body.
fn in_use(lease: &Lease) -> bool {
    Arc::strong_count(&lease.value) > 1
        || lease
            .value
            .get()
            .is_some_and(|patch| Arc::strong_count(&patch.body) > 1)
}
