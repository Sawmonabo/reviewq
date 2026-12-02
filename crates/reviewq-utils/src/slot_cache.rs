//! A short list of keyed slots, each built once by whoever reads it first, the slot used most
//! recently last. The owner keeps its own lock around it, its own rule for what may stay and
//! its own answer when nothing may go.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use tokio::sync::{OnceCell, OwnedSemaphorePermit};

use crate::wait::{Place, Turn};

/// At most `limit` slots, compared by key equality only.
pub struct SlotCache<K: Eq, V, E = ()> {
    slots: VecDeque<Slot<K, V, E>>,
    limit: usize,
}

impl<K: Eq, V, E> SlotCache<K, V, E> {
    pub fn new(limit: usize) -> Self {
        Self {
            slots: VecDeque::new(),
            limit,
        }
    }

    /// Keeps only the slots `keep` accepts.
    pub fn retain(&mut self, keep: impl FnMut(&Slot<K, V, E>) -> bool) {
        self.slots.retain(keep);
    }

    /// The slot under `key`, moved last as the one used most recently.
    pub fn find(&mut self, key: &K) -> Option<&mut Slot<K, V, E>> {
        let index = self.slots.iter().position(|slot| slot.key == *key)?;
        let slot = self.slots.remove(index)?;
        self.slots.push_back(slot);
        self.slots.back_mut()
    }

    pub fn is_full(&self) -> bool {
        self.slots.len() >= self.limit
    }

    /// Removes the first slot, the one used least recently, that `allowed` accepts, and says
    /// whether one went.
    pub fn evict_first(&mut self, mut allowed: impl FnMut(&Slot<K, V, E>) -> bool) -> bool {
        let Some(index) = self.slots.iter().position(&mut allowed) else {
            return false;
        };
        self.slots.remove(index);
        true
    }

    /// Adds a slot not yet built under `key`, last, and returns its cell.
    pub fn push(
        &mut self,
        key: K,
        place: Weak<OwnedSemaphorePermit>,
        extra: E,
    ) -> Arc<OnceCell<V>> {
        let value = Arc::new(OnceCell::new());
        self.slots.push_back(Slot {
            key,
            value: value.clone(),
            place,
            extra,
        });
        value
    }

    /// Keeps the built slots that fit in `budget`, newest to oldest: a built slot whose
    /// `weight` does not fit what is left goes. A slot with no weight costs nothing.
    pub fn trim(&mut self, budget: usize, weight: impl Fn(&V) -> Option<usize>) {
        let mut remaining = budget;
        for index in (0..self.slots.len()).rev() {
            let Some(cost) = self.slots[index].value.get().and_then(&weight) else {
                continue;
            };
            if cost <= remaining {
                remaining -= cost;
            } else {
                self.slots.remove(index);
            }
        }
    }

    /// The slots from the one used least recently to the one used most recently.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Slot<K, V, E>> {
        self.slots.iter()
    }

    /// The slots, as `iter`, to change in place without moving them.
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Slot<K, V, E>> {
        self.slots.iter_mut()
    }

    /// Removes every slot `drop` accepts.
    pub fn remove_where(&mut self, mut drop: impl FnMut(&Slot<K, V, E>) -> bool) {
        self.slots.retain(|slot| !drop(slot));
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

/// One keyed slot. `place` is held by the callers building it, so it is being built while
/// its place has holders; `extra` is what the owner keeps beside it.
pub struct Slot<K, V, E> {
    pub key: K,
    pub value: Arc<OnceCell<V>>,
    pub place: Weak<OwnedSemaphorePermit>,
    pub extra: E,
}

/// The place a caller of `slot` holds while using it: `Some(None)` for a built slot, which
/// needs none; the place its builders hold; or a place taken from `turn` and kept as the
/// slot's. `None` when it needs a place `turn` does not have.
pub fn claim<K, V, E>(slot: &mut Slot<K, V, E>, turn: &mut Turn<'_>) -> Option<Option<Place>> {
    if slot.value.initialized() {
        return Some(None);
    }
    if let Some(place) = slot.place.upgrade() {
        return Some(Some(place));
    }
    let place = turn.take()?;
    slot.place = Arc::downgrade(&place);
    Some(Some(place))
}
