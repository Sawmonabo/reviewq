//! The line of launches: every launch waits here, in arrival order, for one of `SLOTS`, and
//! the service alone paces them. A launch is never refused for waiting, and a repeat of a
//! launch still in line joins it instead of starting another. Each launch is saved in the
//! store's line before it waits and leaves it only at its end, so a restart enters it again.
//! A launch that fails for a passing reason before anything reached the host never ends for
//! it: it gives its slot back and waits at its host's circuit breaker, which lets one launch
//! try at a time until one gets going ([`CircuitBreakers`]). A launch still waiting a day after it entered ends,
//! and one still waiting can be withdrawn.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::launch::LAUNCH_WAIT;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{DeliveryId, ReviewId, SubmissionId};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, SemaphorePermit, watch};

use self::pending::{LaunchRecord, LaunchRequest, QueuedCancel, QueuedLaunch};
use super::LaunchInput;
use super::attempts::{LaunchClaim, LaunchLocator, LaunchReceipt, ObservedLaunchSettings};
use super::circuit_breaker::CircuitBreakers;
use super::progress::{LaunchOutcome, LaunchStart};
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{AgentProvider, SessionProof};
use crate::sessions::ObservedInput;

pub(super) mod pending;
mod retry;

#[cfg(test)]
mod tests;

/// How many launches run at once. An agent's launch may hold its slot until ReviewQ's tools
/// connected in its new conversation, so ReviewQ's own launches have at most this many new
/// MCP connections in progress at any moment, the agent's handshake retries included: below
/// the ten brand-new IPv4 loopback connections in one instant that WSL was measured to accept,
/// with two left for sessions already running. An agent's launch may instead start the agent's
/// program in the background, which must acknowledge within ten seconds, a bound that dozens
/// of processes starting together on one machine could break, so it shares the line too.
pub(in crate::launch) const SLOTS: usize = 8;

/// How many launches that ended unsaved are remembered.
const FAILURES_KEPT: usize = 256;

/// How long a launch may wait in line, from when it entered it, before it ends unstarted:
/// `LAUNCH_WAIT` in milliseconds.
const LONGEST_WAIT_MS: i64 = LAUNCH_WAIT.as_millis() as i64;

/// What a launch that failed for a passing reason waits out, as far as the step that failed
/// tells: a provider, its agent or the Git hosting provider, or ReviewQ itself being busy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WaitCause {
    Provider(ProviderId),
    ReviewQ,
}

/// A launch's preparation that failed with `error` at a step that waits on `on`.
pub(super) struct Blocked {
    pub error: Error,
    pub on: WaitCause,
}

type Key = (ActorScope, SubmissionId);

/// What the queue and a launch's progress read and write in the store: the attempts, their
/// receipts and the saved line.
pub(super) trait LaunchStore: Send + Sync {
    fn launch_receipt(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
        digest: Option<[u8; 32]>,
    ) -> BoxFuture<'_, Result<Option<Snapshot<LaunchReceipt>>, Error>>;

    fn claim_launch(
        &self,
        actor: Actor,
        input: LaunchInput,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<LaunchClaim, Error>>;

    fn check_launch(&self, actor: Actor, id: DeliveryId) -> BoxFuture<'_, Result<(), Error>>;

    /// Saves the agent's private locator of the pending attempt `id`. Without a `job` key, the
    /// save made just before the spawn, it also checks the attempt as `check_launch` does, in
    /// the same transaction, so the spawn that follows never rests on an older check.
    fn record_locator(
        &self,
        actor: Actor,
        id: DeliveryId,
        locator: LaunchLocator,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn record_launch_session(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: SessionProof,
        job: Option<String>,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn record_launch_input(
        &self,
        id: DeliveryId,
        input: ObservedInput,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn register_launch(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: SessionProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<LeadTarget, Error>>;

    fn confirm_job_launch(
        &self,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
        proof: SessionProof,
        job: String,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>>;

    fn finish_launch(
        &self,
        id: DeliveryId,
        state: LaunchOutcome,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>>;

    /// Removes a pending attempt the host never started, which holds no agent session ID, so the
    /// same submission can be admitted again: false, leaving it as it is, for any other.
    fn withdraw_launch(&self, id: DeliveryId) -> BoxFuture<'_, Result<bool, Error>>;

    /// Makes every launch that cannot have outlived the process startable again. A launch
    /// still saved in line whose attempt never reached the host loses the attempt and stays
    /// in line, to be entered again; one whose attempt may have started leaves the line.
    fn recover_launches(&self) -> BoxFuture<'_, Result<(), Error>>;

    /// Saves `request` of `actor` in line and returns when it entered, in Unix milliseconds:
    /// the time it was saved before when the same request is in line already, and
    /// `Conflict` when another request of that submission, or of another review, is.
    fn queue_launch(
        &self,
        actor: Actor,
        request: LaunchRequest,
    ) -> BoxFuture<'_, Result<i64, Error>>;

    /// Cancels the launch `submission` of `actor` saved in line, unless it was claimed: it
    /// keeps its saved row, marked cancelled, so it is no longer listed in the saved line, a
    /// claim of it is refused, and so is a later save of the same submission, until the row
    /// is pruned two days after the launch entered the line.
    fn cancel_queued_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<QueuedCancel, Error>>;

    /// Takes the launch `submission` of `actor` out of the saved line, once it ended. A
    /// cancelled one keeps its row.
    fn dequeue_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<(), Error>>;

    /// Every launch saved in line, in the order they entered it.
    fn queued_launches(&self) -> BoxFuture<'_, Result<Vec<QueuedLaunch>, Error>>;

    /// The attempt saved for `submission` of `actor`, for `review` when given, or else its
    /// place in the saved line, both read at one moment.
    fn launch_record(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<LaunchRecord, Error>>;
}

/// Where a launch is, from entering the line to its end.
#[derive(Clone)]
pub enum LaunchQueueState {
    /// Waiting for a slot. Nothing is checked against the MR or saved yet. With a cause, it
    /// waits out a passing failure, its own or another launch's on the same host.
    Queued(Option<WaitCause>),
    /// Holding a slot: it is checked, saved as an attempt and started.
    Running,
    /// Withdrawn while it waited: it ends without running and leaves the line.
    Withdrawn,
    /// Ended. A failure is kept for `FAILURES_KEPT` later failures; nothing was saved then
    /// unless the store shows the attempt.
    Ended(Box<Result<LaunchStart, Error>>),
}

pub(super) struct Place {
    review: ReviewId,
    /// When it entered the line, in Unix milliseconds, as the store saved it.
    since_ms: i64,
    stage: watch::Sender<LaunchQueueState>,
}

impl Place {
    /// Sets the waiting launch's cause, unless it no longer waits.
    pub(super) fn waits_on(&self, cause: Option<WaitCause>) {
        self.stage.send_if_modified(|stage| match stage {
            LaunchQueueState::Queued(now) if *now != cause => {
                *now = cause;
                true
            }
            _ => false,
        });
    }
}

/// Where a launch is in line and since when it has been there, in Unix milliseconds.
pub struct InLine {
    pub stage: LaunchQueueState,
    pub since_ms: i64,
}

#[derive(Default)]
struct Places {
    known: HashMap<Key, Arc<Place>>,
    failed: VecDeque<(Key, Arc<Place>)>,
}

#[derive(Clone)]
pub(super) struct LaunchQueue {
    slots: Arc<Semaphore>,
    places: Arc<Mutex<Places>>,
    /// Held while a launch is saved in line and given its place, while an ended one leaves
    /// both, and while one is withdrawn, so a repeat either joins a launch with its saved
    /// place or starts anew after both are gone.
    entry_lock: Arc<tokio::sync::Mutex<()>>,
    /// True once the service is stopping. A launch that ends then keeps its saved place, so
    /// the next start enters it again, and one still waiting reads as queued until then.
    stopping: watch::Receiver<bool>,
    breakers: Arc<CircuitBreakers>,
}

impl LaunchQueue {
    /// A line of `SLOTS`, or, when `open` is false, one that refuses every launch at once.
    /// `stopping` turns true when the service begins to stop, before its store closes.
    pub(super) fn new(open: bool, stopping: watch::Receiver<bool>) -> Self {
        let slots = Arc::new(Semaphore::new(SLOTS));
        if !open {
            slots.close();
        }
        Self {
            breakers: Arc::new(CircuitBreakers::new(slots.clone())),
            slots,
            places: Arc::default(),
            entry_lock: Arc::default(),
            stopping,
        }
    }

    /// A slot free now, for work that runs only when no launch waits.
    pub(super) fn try_slot(&self) -> Option<SemaphorePermit<'_>> {
        self.slots.try_acquire().ok()
    }

    /// Whether the service began to stop.
    pub(super) fn stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    /// What `work` gives, or `None` once the service begins to stop first.
    pub(super) async fn unless_stopping<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        unless_stopping(&mut self.stopping.clone(), work).await
    }

    /// Where the launch `submission` of `actor` for `review` is, if it is in line or ended
    /// unsaved while the service runs.
    pub(super) fn stage(
        &self,
        actor: &Actor,
        review: &ReviewId,
        submission: &SubmissionId,
    ) -> Option<InLine> {
        let places = self.places.lock().ok()?;
        let place = places
            .known
            .get(&(actor.scope().clone(), submission.clone()))?;
        (&place.review == review).then(|| InLine {
            stage: place.stage.borrow().clone(),
            since_ms: place.since_ms,
        })
    }

    /// Saves the launch `request` of `actor` in the store's line, puts the launch that
    /// `prepare` makes in line, and runs it on `agent`, whose ID is `provider`, to a recorded
    /// end, in a task of its own: it waits for a slot, in the order launches entered, for up
    /// to a day. Only with the slot is it prepared and claimed, so it is checked against the
    /// MR as it is when it runs and its creation time is when it began to run. A caller that
    /// stops waiting leaves it to run. A repeat of the same request while it has not ended
    /// joins it and starts nothing; one with another request is the store's `Conflict`; one
    /// after an unsaved end starts it again, unless it was withdrawn. Closed slots refuse it
    /// with nothing saved. `prepare` is called for each try, so one after a passing failure
    /// checks the MR again.
    pub(super) async fn enter<F>(
        &self,
        store: Arc<dyn LaunchStore>,
        agent: Arc<dyn AgentProvider>,
        provider: ProviderId,
        actor: Actor,
        request: LaunchRequest,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, Error>
    where
        F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
    {
        // Saved and placed in a task of its own: the save goes on once sent, so a caller that
        // stops waiting must not leave a launch saved in line with no place in it.
        let line = self.clone();
        let launch = retry::Launch {
            store,
            agent,
            provider,
            actor,
            request,
        };
        tokio::spawn(async move { line.admit(launch, prepare).await })
            .await
            .map_err(|_| Error::Internal)?
    }

    /// Names the agent `provider` `name` in what its breaker logs; a launch entered before
    /// then names it by its ID.
    pub(super) fn name_agent(&self, provider: &ProviderId, name: &'static str) {
        self.breakers.breaker(provider, Some(name));
    }

    async fn admit<F>(
        self,
        launch: retry::Launch,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, Error>
    where
        F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
    {
        let entry_lock = self.entry_lock.clone().lock_owned().await;
        if self.slots.is_closed() {
            return Err(Error::Unavailable);
        }
        let key = (
            launch.actor.scope().clone(),
            launch.request.submission.clone(),
        );
        // A cancelled submission is refused here, by the store, which keeps it cancelled.
        let since_ms = launch
            .store
            .queue_launch(launch.actor.clone(), launch.request.clone())
            .await?;
        let placed = self.place(key.clone(), &launch, since_ms);
        let (place, slot, entered) = match placed {
            Ok(Placed::Joined(entered)) => return Ok(entered),
            Ok(Placed::New(place, slot, entered)) => (place, slot, entered),
            Err(error) => {
                let submission = launch.request.submission.clone();
                launch
                    .store
                    .dequeue_launch(launch.actor, submission)
                    .await?;
                return Err(error);
            }
        };
        drop(entry_lock);
        let end = End {
            places: self.places.clone(),
            key,
            place: Some(place.clone()),
        };
        tokio::spawn(retry::run(self, launch, place, end, slot, prepare));
        Ok(entered)
    }

    /// Gives the launch `key` its place, or joins the one it has. Its slot is asked for here,
    /// under the lock, so launches take slots in the order they entered; one whose host's
    /// circuit breaker is open waits there instead.
    fn place(&self, key: Key, launch: &retry::Launch, since_ms: i64) -> Result<Placed, Error> {
        let mut places = self.places.lock().map_err(|_| Error::Internal)?;
        if let Some(place) = places.known.get(&key)
            && !matches!(*place.stage.borrow(), LaunchQueueState::Ended(_))
        {
            return Ok(Placed::Joined(Entered {
                stage: place.stage.subscribe(),
                since_ms: place.since_ms,
                own: false,
            }));
        }
        let held = self.breakers.cause(&launch.provider);
        let slot = match held {
            Some(_) => Slot::Breaker,
            None => match Slot::ask(&self.slots) {
                Slot::Closed => return Err(Error::Unavailable),
                slot => slot,
            },
        };
        let own = matches!(slot, Slot::Held(_));
        let (stage, receiver) = watch::channel(if own {
            LaunchQueueState::Running
        } else {
            LaunchQueueState::Queued(held)
        });
        let place = Arc::new(Place {
            review: launch.request.review.clone(),
            since_ms,
            stage,
        });
        places.known.insert(key, place.clone());
        Ok(Placed::New(
            place,
            slot,
            Entered {
                stage: receiver,
                since_ms,
                own,
            },
        ))
    }

    /// Withdraws the launch `submission` of `actor` for `review` while it waits for a slot:
    /// the store cancels it first, which leaves it out of the saved line, refuses to claim it
    /// and refuses a later start of the same submission, and then it leaves the line. One
    /// holding a slot, saved as an attempt, or ended is the `Conflict` its receipt explains;
    /// one never seen, or cancelled already, is `NotFound`.
    pub(super) async fn withdraw(
        &self,
        store: &dyn LaunchStore,
        actor: &Actor,
        review: &ReviewId,
        submission: &SubmissionId,
    ) -> Result<(), Error> {
        let _entry_lock = self.entry_lock.lock().await;
        let key = (actor.scope().clone(), submission.clone());
        let place = self
            .places
            .lock()
            .map_err(|_| Error::Internal)?
            .known
            .get(&key)
            .cloned();
        match &place {
            Some(place) if &place.review != review => return Err(Error::NotFound),
            Some(place) if !matches!(*place.stage.borrow(), LaunchQueueState::Queued(_)) => {
                return Err(Error::Conflict);
            }
            Some(_) => {}
            None => match store
                .launch_record(actor.clone(), Some(review.clone()), submission.clone())
                .await?
            {
                LaunchRecord::Saved(_) => return Err(Error::Conflict),
                // Saved in line and not entered again yet, as at startup.
                LaunchRecord::Queued(_) => {}
                LaunchRecord::Unknown => return Err(Error::NotFound),
            },
        }
        // The saved state changes first, so a store that cannot save it leaves the launch as
        // it was, and a launch given a slot meanwhile is refused at its claim.
        match store
            .cancel_queued_launch(actor.clone(), submission.clone())
            .await?
        {
            QueuedCancel::Cancelled => {}
            QueuedCancel::Claimed => return Err(Error::Conflict),
            QueuedCancel::Missing => return Err(Error::NotFound),
        }
        if let Some(place) = place {
            // The one point a waiting launch is withdrawn or starts. One that started first
            // ends at its claim, which the store refuses, with nothing started.
            let withdrawn = place.stage.send_if_modified(|stage| {
                let waiting = matches!(stage, LaunchQueueState::Queued(_));
                if waiting {
                    *stage = LaunchQueueState::Withdrawn;
                }
                waiting
            });
            if withdrawn {
                let mut places = self.places.lock().map_err(|_| Error::Internal)?;
                remove(&mut places.known, &key, &place);
            }
        }
        eprintln!("Launch {submission} was withdrawn from the line before it started.");
        Ok(())
    }
}

/// A slot taken at once, the wait for one, already in line, a wait at the host's circuit
/// breaker before either, or none, from a line that refuses every launch.
pub(super) enum Slot {
    Held(OwnedSemaphorePermit),
    Waiting(Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>),
    Breaker,
    Closed,
}

impl Slot {
    /// A slot from `slots`, asked for now, so launches take slots in the order they ask.
    pub(super) fn ask(slots: &Arc<Semaphore>) -> Self {
        let mut waiting = Box::pin(slots.clone().acquire_owned());
        match waiting
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(Ok(slot)) => Self::Held(slot),
            Poll::Ready(Err(_)) => Self::Closed,
            Poll::Pending => Self::Waiting(waiting),
        }
    }
}

/// A launch in line, as one caller entered it.
pub struct Entered {
    stage: watch::Receiver<LaunchQueueState>,
    since_ms: i64,
    own: bool,
}

impl Entered {
    /// Whether this caller started the launch and it holds a slot now, so waiting for its end
    /// is waiting for its work rather than for its turn.
    pub fn own(&self) -> bool {
        self.own
    }

    /// Where the launch is now.
    pub fn stage(&self) -> LaunchQueueState {
        self.stage.borrow().clone()
    }

    /// When the launch entered the line, in Unix milliseconds.
    pub fn since_ms(&self) -> i64 {
        self.since_ms
    }

    /// How the launch ended; one withdrawn meanwhile is `NotFound`, as nothing of it is left.
    pub async fn ended(mut self) -> Result<LaunchStart, Error> {
        self.watch(false).await.unwrap_or(Err(Error::NotFound))
    }

    /// How the launch ended, or `None` once it is back in line after it held a slot, or
    /// withdrawn: a launch that waits out a passing failure is not waited for.
    pub async fn settled(mut self) -> Option<Result<LaunchStart, Error>> {
        self.watch(true).await
    }

    async fn watch(&mut self, requeued: bool) -> Option<Result<LaunchStart, Error>> {
        let mut ran = false;
        loop {
            match &*self.stage.borrow_and_update() {
                LaunchQueueState::Ended(result) => return Some((**result).clone()),
                LaunchQueueState::Running => ran = true,
                LaunchQueueState::Withdrawn => return None,
                LaunchQueueState::Queued(_) if ran && requeued => return None,
                LaunchQueueState::Queued(_) => {}
            }
            if self.stage.changed().await.is_err() {
                return Some(match &*self.stage.borrow() {
                    LaunchQueueState::Ended(result) => (**result).clone(),
                    _ => Err(Error::Internal),
                });
            }
        }
    }
}

enum Placed {
    Joined(Entered),
    New(Arc<Place>, Slot, Entered),
}

/// Ends a launch's place: a saved end leaves the line, since the store answers for it from
/// then on; an unsaved one stays among the last failures. A task that never finished, such as
/// one that panicked or one stopped at shutdown, ends as `Internal`, so no caller waits for it
/// forever, and stays in the saved line for the next start.
pub(super) struct End {
    places: Arc<Mutex<Places>>,
    key: Key,
    place: Option<Arc<Place>>,
}

impl End {
    /// Starts the launch with its slot, unless it was withdrawn: the one point that decides.
    /// One placed with a slot reads as running already.
    pub(super) fn start(&self) -> bool {
        self.place.as_ref().is_some_and(|place| {
            let mut started = false;
            place.stage.send_if_modified(|stage| match stage {
                LaunchQueueState::Queued(_) => {
                    *stage = LaunchQueueState::Running;
                    started = true;
                    true
                }
                LaunchQueueState::Running => {
                    started = true;
                    false
                }
                _ => false,
            });
            started
        })
    }

    /// Back in line, waiting out `cause`.
    pub(super) fn queued(&self, cause: Option<WaitCause>) {
        if let Some(place) = &self.place {
            place.stage.send_if_modified(|stage| {
                let running = matches!(stage, LaunchQueueState::Running);
                if running {
                    *stage = LaunchQueueState::Queued(cause);
                }
                running
            });
        }
    }

    /// Leaves the place as it is: withdrawn, or waiting while the service stops, where it
    /// reads as queued until the next start enters it again.
    pub(super) fn keep(mut self, cause: Option<WaitCause>) {
        if let Some(place) = self.place.take() {
            place.stage.send_if_modified(|stage| {
                let running = matches!(stage, LaunchQueueState::Running);
                if running {
                    *stage = LaunchQueueState::Queued(cause);
                }
                running
            });
        }
    }

    pub(super) fn finish(mut self, result: Result<LaunchStart, Error>) {
        self.settle(result);
    }

    fn settle(&mut self, result: Result<LaunchStart, Error>) {
        let Some(place) = self.place.take() else {
            return;
        };
        let failed = result.is_err();
        place
            .stage
            .send_replace(LaunchQueueState::Ended(Box::new(result)));
        let Ok(mut places) = self.places.lock() else {
            return;
        };
        if failed {
            places.failed.push_back((self.key.clone(), place));
            while places.failed.len() > FAILURES_KEPT {
                if let Some((key, old)) = places.failed.pop_front() {
                    remove(&mut places.known, &key, &old);
                }
            }
        } else {
            remove(&mut places.known, &self.key, &place);
        }
    }
}

impl Drop for End {
    fn drop(&mut self) {
        self.settle(Err(Error::Internal));
    }
}

/// How long until a launch that entered the line at `since_ms` has waited its longest.
pub(super) fn left_to_wait(since_ms: i64) -> Duration {
    let left = since_ms.saturating_add(LONGEST_WAIT_MS) - now_ms();
    Duration::from_millis(u64::try_from(left).unwrap_or(0))
}

/// What `work` gives, or `None` once the service begins to stop first. A sender gone, as in a
/// line nothing stops, never counts as stopping.
async fn unless_stopping<T>(
    stopping: &mut watch::Receiver<bool>,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut work = std::pin::pin!(work);
    let mut stopped = std::pin::pin!(async {
        if stopping.wait_for(|stopping| *stopping).await.is_err() {
            std::future::pending::<()>().await;
        }
    });
    std::future::poll_fn(|context| {
        if let Poll::Ready(value) = work.as_mut().poll(context) {
            return Poll::Ready(Some(value));
        }
        stopped.as_mut().poll(context).map(|()| None)
    })
    .await
}

/// The time now in Unix milliseconds, as the store saves when a launch entered the line.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Removes `place` under `key`, unless a later launch of the same submission took it over.
fn remove(known: &mut HashMap<Key, Arc<Place>>, key: &Key, place: &Arc<Place>) {
    if known
        .get(key)
        .is_some_and(|known| Arc::ptr_eq(known, place))
    {
        known.remove(key);
    }
}
