//! The observation of one review's discussions: the pages and drafts read from the Git host
//! under one discussion scope, kept for a short while so paging through them reads each page
//! once.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::provider::MergeRequestId;
use reviewq_utils::slot_cache::{SlotCache, claim};
use reviewq_utils::wait::{Place, Places, Turn};
use tokio::sync::{OnceCell, OwnedSemaphorePermit};
use tokio::time::Instant as Deadline;

use super::DiscussionScope;
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::discussions::{
    Discussion, DiscussionAnchor, DiscussionDraft, DiscussionNote,
};

const OBSERVATIONS: usize = 5;
const RETAINED_BYTES: usize = 8 * 1024 * 1024 / OBSERVATIONS;
const RETAINED_PAGES: usize = 64;
const LIFETIME: Duration = Duration::from_secs(45);

/// The observations of up to `OBSERVATIONS` reviews, one each.
pub struct DiscussionCache {
    entries: Mutex<VecDeque<Entry>>,
    /// One per observation in use, so a caller holding one always finds an observation to
    /// replace when it needs a new one.
    uses: Places,
}

impl DiscussionCache {
    /// The observation of `source`'s discussions in `scope`, with its place among
    /// `OBSERVATIONS`. A caller of an observation in use joins its place; a caller that needs
    /// an observation no one is using waits until `deadline` for a place when every place is
    /// in use, and joins the observation if another caller opens it meanwhile. Keep the
    /// place while using the observation.
    pub async fn observe(
        &self,
        source: &MrIdentity,
        mr_id: Option<&MergeRequestId>,
        scope: &DiscussionScope,
        deadline: Deadline,
    ) -> Result<(Place, Arc<Observation>), Error> {
        let mut turn = self.uses.turn(deadline);
        loop {
            if let Some(found) = self.find_or_open(source, mr_id, scope, &mut turn)? {
                return Ok(found);
            }
            turn.wait().await?;
        }
    }

    /// The observation and its place, or `None` when it needs a place `turn` does not have.
    fn find_or_open(
        &self,
        source: &MrIdentity,
        mr_id: Option<&MergeRequestId>,
        scope: &DiscussionScope,
        turn: &mut Turn<'_>,
    ) -> Result<Option<(Place, Arc<Observation>)>, Error> {
        let mut entries = self.entries.lock().map_err(|_| Error::Internal)?;
        let now = Instant::now();
        entries.retain(|entry| entry.observation.expires > now);
        if let Some(index) = entries.iter().position(|entry| entry.source == *source) {
            let existing = &entries[index];
            let same = existing.epoch == scope.epoch
                && existing.mr_id.as_ref() == mr_id
                && existing.revision == scope.revision;
            if (!same && existing.journal_head > scope.journal_head)
                || (existing.epoch > scope.epoch && scope.journal_head <= existing.journal_head)
                || scope
                    .observation
                    .as_ref()
                    .is_some_and(|id| !same || id != &existing.observation.id)
            {
                return Err(Error::CursorExpired);
            }
            if same {
                let mut entry = entries.remove(index).ok_or(Error::Internal)?;
                let place = entry.place.upgrade().or_else(|| {
                    let place = turn.take()?;
                    entry.place = Arc::downgrade(&place);
                    Some(place)
                });
                if place.is_some() {
                    entry.journal_head = entry.journal_head.max(scope.journal_head);
                }
                let observation = entry.observation.clone();
                entries.push_back(entry);
                return Ok(place.map(|place| (place, observation)));
            }
        }
        if scope.observation.is_some() {
            return Err(Error::CursorExpired);
        }
        let Some(place) = turn.take() else {
            return Ok(None);
        };
        // A newer scope replaces the source's observation; its callers keep their own copy.
        entries.retain(|entry| entry.source != *source);
        while entries.len() >= OBSERVATIONS {
            // The caller's place leaves at most `OBSERVATIONS - 1` observations in use.
            let index = entries
                .iter()
                .position(|entry| entry.place.strong_count() == 0)
                .ok_or(Error::Internal)?;
            entries.remove(index);
        }
        let observation = Arc::new(Observation {
            id: uuid::Uuid::new_v4().to_string(),
            opened: now,
            expires: now + LIFETIME,
            pages: Mutex::new(SlotCache::new(RETAINED_PAGES)),
            page_uses: Places::new(RETAINED_PAGES),
            drafts: OnceCell::const_new(),
        });
        entries.push_back(Entry {
            source: source.clone(),
            mr_id: mr_id.cloned(),
            revision: scope.revision.clone(),
            epoch: scope.epoch,
            journal_head: scope.journal_head,
            observation: observation.clone(),
            place: Arc::downgrade(&place),
        });
        Ok(Some((place, observation)))
    }

    pub fn check(
        &self,
        source: &MrIdentity,
        scope: &DiscussionScope,
        observation: &Arc<Observation>,
    ) -> Result<(), Error> {
        let entries = self.entries.lock().map_err(|_| Error::Internal)?;
        if observation.expires > Instant::now()
            && entries.iter().any(|entry| {
                &entry.source == source
                    && entry.epoch == scope.epoch
                    && Arc::ptr_eq(&entry.observation, observation)
            })
        {
            Ok(())
        } else {
            Err(Error::CursorExpired)
        }
    }

    /// Drops the cached observation of `source` opened before `started` whose page rows differ
    /// from `current`; true when it did.
    pub fn invalidate_if_changed(
        &self,
        source: &MrIdentity,
        started: Instant,
        current: &[Option<[u8; 32]>],
    ) -> Result<bool, Error> {
        let mut entries = self.entries.lock().map_err(|_| Error::Internal)?;
        let Some(index) = entries.iter().position(|entry| entry.source == *source) else {
            return Ok(false);
        };
        let scope = &entries[index].observation;
        if scope.opened > started {
            return Ok(false);
        }
        let changed = scope
            .pages
            .lock()
            .map_err(|_| Error::Internal)?
            .iter()
            .any(|slot| {
                let Some(read) = slot
                    .value
                    .get()
                    .and_then(Option::as_ref)
                    .filter(|read| read.started <= started)
                else {
                    return false;
                };
                let (page, limit) = slot.key;
                let start = (page as usize - 1) * usize::from(limit);
                let end = (start + usize::from(limit)).min(current.len());
                current.get(start..end) != Some(read.fingerprint.as_slice())
                    || read.next.is_some() != (end < current.len())
            });
        if changed {
            entries.remove(index);
        }
        Ok(changed)
    }
}

impl Default for DiscussionCache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            uses: Places::new(OBSERVATIONS),
        }
    }
}

struct Entry {
    source: MrIdentity,
    mr_id: Option<MergeRequestId>,
    revision: String,
    epoch: EventCursor,
    journal_head: EventCursor,
    observation: Arc<Observation>,
    /// Held by every caller using the observation; it is in use while its place is held.
    place: Weak<OwnedSemaphorePermit>,
}

/// One review's discussions under one scope: its pages, keyed by page and size, and its drafts.
pub struct Observation {
    pub id: String,
    opened: Instant,
    expires: Instant,
    /// A page's place is held by the callers reading it from the Git host or waiting for it. A
    /// page already read needs no place: dropping it from the list never affects a caller
    /// holding it.
    pages: Mutex<SlotCache<(u32, u16), Option<Page>>>,
    /// One per page being read from the Git host, so a reader holding one always finds a page
    /// to replace.
    page_uses: Places,
    pub drafts: OnceCell<Drafts>,
}

impl Observation {
    /// The slot of one page. A page already read answers at once, and a reader of a page
    /// being read joins its readers' place; only a reader that starts a page waits until
    /// `deadline` for one of `RETAINED_PAGES` places when every place is reading a page, and
    /// joins the page if another reader starts it meanwhile. Keep the place while using the
    /// slot.
    pub async fn page(
        &self,
        page: u32,
        limit: u16,
        deadline: Deadline,
    ) -> Result<(Option<Place>, PageCell), Error> {
        let mut turn = self.page_uses.turn(deadline);
        loop {
            if let Some(found) = self.page_slot((page, limit), &mut turn)? {
                return Ok(found);
            }
            turn.wait().await?;
        }
    }

    /// The page's slot and place, or `None` when it needs a place `turn` does not have.
    fn page_slot(
        &self,
        address: (u32, u16),
        turn: &mut Turn<'_>,
    ) -> Result<Option<(Option<Place>, PageCell)>, Error> {
        let mut pages = self.pages.lock().map_err(|_| Error::Internal)?;
        pages.retain(|slot| slot.value.initialized() || slot.place.strong_count() > 0);
        if let Some(slot) = pages.find(&address) {
            let place = claim(slot, turn);
            return Ok(place.map(|place| (place, slot.value.clone())));
        }
        let Some(place) = turn.take() else {
            return Ok(None);
        };
        // The caller's place leaves at most `RETAINED_PAGES - 1` pages being read.
        if pages.is_full() && !pages.evict_first(|slot| slot.place.strong_count() == 0) {
            return Err(Error::Internal);
        }
        let slot = pages.push(address, Arc::downgrade(&place), ());
        Ok(Some((Some(place), slot)))
    }

    /// Keeps the pages read that fit beside the drafts in `RETAINED_BYTES`, newest first.
    pub fn trim(&self) -> Result<(), Error> {
        let mut pages = self.pages.lock().map_err(|_| Error::Internal)?;
        let drafts = self.drafts.get().map_or(0, |drafts| drafts.weight);
        pages.trim(RETAINED_BYTES.saturating_sub(drafts), |page| {
            page.as_ref().map(|page| page.weight)
        });
        Ok(())
    }
}

pub type PageCell = Arc<OnceCell<Option<Page>>>;

pub struct Page {
    pub items: Arc<[Discussion]>,
    pub next: Option<u32>,
    pub weight: usize,
    pub limited: bool,
    pub fingerprint: Vec<Option<[u8; 32]>>,
    pub started: Instant,
}

pub struct Drafts {
    pub items: Arc<[DiscussionDraft]>,
    pub weight: usize,
    pub limited: bool,
    pub fingerprint: [u8; 32],
}

/// What a discussion holds in memory, counted against `RETAINED_BYTES`.
pub fn discussion_bytes(thread: &Discussion) -> usize {
    size_of::<Discussion>()
        + thread.id.capacity()
        + anchor_bytes(thread.anchor.as_ref())
        + thread.notes.capacity() * size_of::<DiscussionNote>()
        + thread
            .notes
            .iter()
            .map(|note| note.body.capacity() + note.author.capacity())
            .sum::<usize>()
}

/// What a draft note holds in memory, counted against `RETAINED_BYTES`.
pub fn draft_bytes(note: &DiscussionDraft) -> usize {
    size_of::<DiscussionDraft>()
        + note.body.capacity()
        + note.author.capacity()
        + note.parent.as_ref().map_or(0, String::capacity)
        + anchor_bytes(note.anchor.as_ref())
}

fn anchor_bytes(anchor: Option<&DiscussionAnchor>) -> usize {
    anchor.map_or(0, |a| {
        a.old_path.capacity()
            + a.new_path.capacity()
            + a.base_sha.as_str().len()
            + a.start_sha.as_str().len()
            + a.head_sha.as_str().len()
    })
}
