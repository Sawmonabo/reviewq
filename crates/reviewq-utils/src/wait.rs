//! How a call waits for its turn. A call that finds every slot, queue place or lock taken
//! waits until one is free, in arrival order, instead of being refused: only a real limit
//! refuses a call. A caller with a deadline of its own, such as an MCP tool call, is cut by that
//! deadline first. The helpers here bound a wait by a deadline the caller gives. A wait whose
//! every holder ahead ends by bounds of its own may instead have no deadline, so nothing is
//! refused for waiting behind others: a launch's wait for its slot, a Git host's or issue
//! tracker's request's wait for its permit, an agent's catalogue read's wait for its place in
//! the connection's queue, and an agent's launch's wait for its place among the conversations
//! loading. The bound is on waiting only: work a call has started runs under its own bounds. A
//! call that waits more than once before its work takes one deadline and spends it across those
//! waits; a call that also waits between pieces of work spends one `Budget`, which counts only
//! the time it waits. Either way all its waits together last at most the limit the caller
//! chose.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, SemaphorePermit, watch};
use tokio::time::Instant;

use crate::WaitError;

/// How often a wait on a blocking thread looks at its caller's stop flag.
const STOP_CHECK: Duration = Duration::from_millis(50);

/// The time a call may still spend waiting, for a call that waits between pieces of work, as
/// a search does for a document it reaches partway through its scan. Each wait is given what
/// is left as its deadline and spends only the time it took, so the work between waits uses
/// none of it.
pub struct Budget {
    left: Mutex<Duration>,
}

impl Budget {
    /// A budget of `limit` in all.
    pub fn new(limit: Duration) -> Self {
        Self {
            left: Mutex::new(limit),
        }
    }

    /// Runs one wait, given what is left as its deadline, and spends the time it took.
    pub fn spend<T>(&self, wait: impl FnOnce(Instant) -> T) -> T {
        let started = Instant::now();
        let value = wait(started + self.left());
        self.take(started.elapsed());
        value
    }

    /// `spend` for a wait that is awaited.
    pub async fn spend_async<F: Future>(&self, wait: impl FnOnce(Instant) -> F) -> F::Output {
        let started = Instant::now();
        let value = wait(started + self.left()).await;
        self.take(started.elapsed());
        value
    }

    fn left(&self) -> Duration {
        *self.left.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self, spent: Duration) {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        *left = left.saturating_sub(spent);
    }
}

/// One of a cache's places, shared by every caller using one entry. The entry keeps a
/// `Weak` copy, so a caller of an entry in use joins its place, and the place is free again
/// when the entry's last caller lets go of it. A cache that bounds its entries in use by its
/// places therefore holds a place per entry, never per caller.
pub type Place = Arc<OwnedSemaphorePermit>;

/// The places of one cache, with word to the callers waiting for one whenever a caller takes
/// a place for an entry, so a waiter joins an entry another caller made meanwhile instead of
/// waiting for a place of its own.
pub struct Places {
    slots: Arc<Semaphore>,
    taken: watch::Sender<()>,
}

impl Places {
    pub fn new(count: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(count)),
            taken: watch::channel(()).0,
        }
    }

    /// A caller's turn for a place, waiting until `deadline` at the latest.
    pub fn turn(&self, deadline: Instant) -> Turn<'_> {
        Turn {
            places: self,
            seen: self.taken.subscribe(),
            held: None,
            queued: None,
            deadline,
        }
    }

    /// The places no entry holds.
    pub fn free(&self) -> usize {
        self.slots.available_permits()
    }
}

type Queued = Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>;

/// One caller's turn for a place. The caller looks its entry up under the cache's own lock
/// and calls `take` only when the entry needs a place no one holds; when `take` has none, it
/// lets go of the lock, `wait`s, and looks again. The turn is marked as having seen every
/// place taken before it began and before each `wait` returns, so a place another caller takes
/// after a look always wakes the next `wait`.
pub struct Turn<'a> {
    places: &'a Places,
    seen: watch::Receiver<()>,
    held: Option<OwnedSemaphorePermit>,
    /// The caller's place in line, kept across looks so it never loses its turn.
    queued: Option<Queued>,
    deadline: Instant,
}

impl Turn<'_> {
    /// The place this turn was given, or one that is free now, behind no earlier waiter. A
    /// caller takes one only to make an entry or restart one, under the cache's lock, so the
    /// waiters it wakes find that entry when they get the lock.
    pub fn take(&mut self) -> Option<Place> {
        let permit = self
            .held
            .take()
            .or_else(|| self.places.slots.clone().try_acquire_owned().ok())?;
        self.places.taken.send_replace(());
        Some(Arc::new(permit))
    }

    /// Waits until this turn is given a place or another caller takes one, whichever is
    /// first, keeping its place in line; `Deadline` once the deadline passes.
    pub async fn wait(&mut self) -> Result<(), WaitError> {
        until(self.deadline, self.next()).await?
    }

    /// Waits like `wait`, from a blocking thread, leaving once `stop` is set.
    pub fn wait_blocking(&mut self, stop: &AtomicBool) -> Result<(), WaitError> {
        let deadline = self.deadline;
        blocking(self.next(), deadline, stop)?
    }

    async fn next(&mut self) -> Result<(), WaitError> {
        let Self {
            places,
            seen,
            held,
            queued,
            ..
        } = self;
        let line = queued.get_or_insert_with(|| Box::pin(places.slots.clone().acquire_owned()));
        let mut taken = pin!(seen.changed());
        let given = poll_fn(|context| {
            if let Poll::Ready(permit) = line.as_mut().poll(context) {
                return Poll::Ready(Some(permit));
            }
            // Its sender lives as long as the places, so only a place taken wakes it.
            taken.as_mut().poll(context).map(|_| None)
        })
        .await;
        if let Some(permit) = given {
            *queued = None;
            *held = Some(permit.map_err(|_| WaitError::Closed)?);
        }
        Ok(())
    }
}

/// Awaits `turn` until `deadline`, answering `Deadline` past it.
pub async fn until<T>(deadline: Instant, turn: impl Future<Output = T>) -> Result<T, WaitError> {
    tokio::time::timeout_at(deadline, turn)
        .await
        .map_err(|_| WaitError::Deadline)
}

/// Awaits `turn` until `deadline` from a blocking thread of the runtime, and leaves with
/// `Closed` once `stop` is set, so a caller that went away frees what it holds.
pub fn blocking<T>(
    turn: impl Future<Output = T>,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<T, WaitError> {
    let runtime = Handle::try_current().map_err(|_| WaitError::Internal)?;
    // The same future is polled throughout, so the call keeps its place in the queue.
    let mut turn = pin!(turn);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(WaitError::Closed);
        }
        // The turn is looked at before the deadline, so one that is free needs no time left.
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(value) =
            runtime.block_on(tokio::time::timeout(left.min(STOP_CHECK), turn.as_mut()))
        {
            return Ok(value);
        }
        if left <= STOP_CHECK {
            return Err(WaitError::Deadline);
        }
    }
}

/// Waits for one of `slots` until `deadline`. A closed semaphore answers `Closed`.
pub async fn permit_until(
    slots: &Semaphore,
    deadline: Instant,
) -> Result<SemaphorePermit<'_>, WaitError> {
    until(deadline, slots.acquire())
        .await?
        .map_err(|_| WaitError::Closed)
}

/// Waits for one of `slots` until `deadline`, as a permit that owns its semaphore.
pub async fn owned_until(
    slots: Arc<Semaphore>,
    deadline: Instant,
) -> Result<OwnedSemaphorePermit, WaitError> {
    until(deadline, slots.acquire_owned())
        .await?
        .map_err(|_| WaitError::Closed)
}
