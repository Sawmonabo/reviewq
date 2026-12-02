//! A bounded cache whose items go once nobody has used them for a while. The cache keeps
//! only each item's last use and picks what goes; its owner keeps its own lock, sweeps when
//! it chooses and gives its own answer when the cache is full.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Items keyed by `K`, at most `limit` of them, each kept while its idle time is within
/// `lifetime` or while its owner says it is in use.
pub struct IdleCache<K, V> {
    items: HashMap<K, Item<V>>,
    limit: usize,
    lifetime: Duration,
    boundary: Boundary,
}

impl<K: Clone + Eq + Hash, V> IdleCache<K, V> {
    pub fn new(limit: usize, lifetime: Duration, boundary: Boundary) -> Self {
        Self {
            items: HashMap::new(),
            limit,
            lifetime,
            boundary,
        }
    }

    /// Removes every item idle past its lifetime at `now` that `in_use` does not hold.
    pub fn expire(&mut self, now: Instant, in_use: impl Fn(&V) -> bool) {
        let (lifetime, boundary) = (self.lifetime, self.boundary);
        self.items.retain(|_, item| {
            boundary.keeps(now.duration_since(item.used), lifetime) || in_use(&item.value)
        });
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.items.get(key).map(|item| &item.value)
    }

    /// Marks the item under `key` as used at `now`.
    pub fn touch(&mut self, key: &K, now: Instant) {
        if let Some(item) = self.items.get_mut(key) {
            item.used = now;
        }
    }

    /// Keeps `value` under `key`, used at `now`. A key already held is replaced and nothing
    /// else goes; at the limit, the item unused longest that `in_use` does not hold goes, and
    /// `Full` answers when every item is held.
    pub fn insert(
        &mut self,
        key: K,
        value: V,
        now: Instant,
        in_use: impl Fn(&V) -> bool,
    ) -> Result<&mut V, Full> {
        if !self.items.contains_key(&key) && self.items.len() >= self.limit {
            let oldest = self
                .items
                .iter()
                .filter(|(_, item)| !in_use(&item.value))
                .min_by_key(|(_, item)| item.used)
                .map(|(key, _)| key.clone())
                .ok_or(Full)?;
            self.items.remove(&oldest);
        }
        let item = Item { value, used: now };
        Ok(&mut self.items.entry(key).insert_entry(item).into_mut().value)
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.items.remove(key).map(|item| item.value)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Where an item's lifetime ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Boundary {
    /// Kept while its idle time is below the lifetime.
    KeepBelow,
    /// Kept while its idle time is at most the lifetime.
    KeepThrough,
}

impl Boundary {
    fn keeps(self, idle: Duration, lifetime: Duration) -> bool {
        match self {
            Self::KeepBelow => idle < lifetime,
            Self::KeepThrough => idle <= lifetime,
        }
    }
}

/// Every item is in use, so none can go to make room.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Full;

struct Item<V> {
    value: V,
    used: Instant,
}
