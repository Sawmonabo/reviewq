//! The ticket openings read in the last minute, so opening the same ticket again rechecks
//! only its comments.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{
    CommentOrder, TicketComment, TicketCommentPage, TicketOpening,
};
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::IssueId;
use reviewq_utils::slot_cache::SlotCache;
use tokio::sync::OnceCell;

const MAX_ENTRIES: usize = 10;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const LIFETIME: Duration = Duration::from_secs(60);

pub(in crate::jira) struct Cache {
    entries: Mutex<SlotCache<Key, Cached>>,
}

impl Cache {
    pub(in crate::jira) async fn read<F, Check>(
        &self,
        ticket: TicketKey,
        estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
        fetch: impl FnOnce() -> F,
        recheck: impl FnOnce(IssueId) -> Check,
    ) -> Result<TicketOpening, Error>
    where
        F: Future<Output = Result<TicketOpening, Error>>,
        Check: Future<Output = Result<TicketCommentPage, Error>>,
    {
        let Some(load) = self.slot(Key {
            ticket,
            estimate_fields,
            limit,
            order,
        }) else {
            return fetch().await;
        };
        // Requests coalesced on the initial read share its live Jira authorization.
        let reused = load.initialized();
        let cached = load
            .get_or_try_init(|| async {
                let expires = Instant::now() + LIFETIME;
                let detail = fetch().await?;
                let bytes = retained_bytes(&detail);
                Ok::<_, Error>(Cached {
                    detail,
                    expires,
                    bytes,
                })
            })
            .await?;
        self.trim();
        if reused {
            let comments = recheck(cached.detail.comments.issue.clone()).await?;
            Ok(TicketOpening {
                detail: cached.detail.detail.clone(),
                comments,
            })
        } else {
            Ok(cached.detail.clone())
        }
    }

    pub(in crate::jira) fn clear(&self) {
        self.entries().clear();
    }

    pub(in crate::jira) fn remove(&self, ticket: &TicketKey) {
        self.entries()
            .remove_where(|slot| slot.key.ticket == *ticket);
    }

    fn entries(&self) -> MutexGuard<'_, SlotCache<Key, Cached>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The opening's slot: a built one until it expires, or one a reader is still building.
    /// `None` when every slot is in use and none is built, so the caller reads without the
    /// cache.
    fn slot(&self, key: Key) -> Option<Arc<OnceCell<Cached>>> {
        let mut entries = self.entries();
        let now = Instant::now();
        entries.retain(|slot| match slot.value.get() {
            Some(value) => value.expires > now,
            None => Arc::strong_count(&slot.value) > 1,
        });
        if let Some(slot) = entries.find(&key) {
            return Some(slot.value.clone());
        }
        if entries.is_full() && !entries.evict_first(|slot| slot.value.initialized()) {
            return None;
        }
        Some(entries.push(key, Weak::new(), ()))
    }

    fn trim(&self) {
        self.entries().trim(MAX_BYTES, |cached| Some(cached.bytes));
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::new(SlotCache::new(MAX_ENTRIES)),
        }
    }
}

#[derive(Eq, PartialEq)]
struct Key {
    ticket: TicketKey,
    estimate_fields: Vec<String>,
    limit: u16,
    order: CommentOrder,
}

struct Cached {
    detail: TicketOpening,
    expires: Instant,
    bytes: usize,
}

fn retained_bytes(opening: &TicketOpening) -> usize {
    let detail = &opening.detail;
    let comments = &opening.comments;
    size_of::<Cached>()
        + detail.identity.key.as_str().len()
        + detail.identity.title.capacity()
        + comments.url.capacity()
        + [
            &detail.status,
            &detail.priority,
            &detail.assignee,
            &detail.assignee_id,
            &detail.reporter,
            &detail.reporter_id,
            &detail.issue_type,
            &detail.description,
        ]
        .into_iter()
        .filter_map(Option::as_ref)
        .map(String::capacity)
        .sum::<usize>()
        + [&detail.labels, &detail.components]
            .into_iter()
            .map(|list| {
                list.capacity() * size_of::<String>()
                    + list.iter().map(String::capacity).sum::<usize>()
            })
            .sum::<usize>()
        + comments.items.capacity() * size_of::<TicketComment>()
        + comments
            .items
            .iter()
            .map(|comment| {
                comment.body.capacity()
                    + comment.author.as_ref().map_or(0, String::capacity)
                    + comment.author_id.as_ref().map_or(0, String::capacity)
            })
            .sum::<usize>()
}
