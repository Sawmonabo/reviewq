//! The line of launches: every launch waits here, in arrival order, for one of `SLOTS`, and
//! the service alone paces them. A launch is never refused for waiting, and a repeat of a
//! launch still in line joins it instead of starting another. Each launch is saved in the
//! store's line before it waits and leaves it only at its end, so a restart enters it again.
//! A launch that fails for a passing reason before anything reached the host never ends for
//! it: it gives its slot back and waits at its host's gate, which lets one launch try at a
//! time until one gets going ([`gate`]). A launch still waiting a day after it entered ends,
//! and one still waiting can be withdrawn.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reviewq_domain::identity::{ReviewId, SubmissionId};
use reviewq_domain::session::HostProvider;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use tokio::sync::{SemaphorePermit, watch};

use super::{LaunchInput, LaunchRecord, LaunchRequest, LaunchStart, LaunchStore, NativeLauncher};
use crate::access::{Actor, ActorScope, AppError, SourceProblem};

mod gate;
mod task;

use gate::Gates;

/// How many launches run at once. A Codex launch holds its slot until ReviewQ's tools
/// connected in its new conversation, so ReviewQ's own launches have at most this many new
/// MCP connections in progress at any moment, Codex's handshake retries included: below the
/// ten brand-new IPv4 loopback connections in one instant that WSL was measured to accept,
/// with two left for sessions already running. A Claude launch shares the line because each
/// starts a `claude --bg` process that must acknowledge within ten seconds, a bound that
/// dozens of processes starting together on one machine could break.
pub(super) const SLOTS: usize = 8;

/// How many launches that ended unsaved, and how many withdrawn submissions, are remembered.
const FAILURES_KEPT: usize = 256;

/// How long a launch may wait in line, from when it entered it, before it ends unstarted.
const LONGEST_WAIT_MS: i64 = 24 * 60 * 60 * 1000;

/// Whether a launch that failed with `error` before anything reached the host can start if it
/// tries again unchanged: ReviewQ, the host or GitLab was busy or unreachable for now. These
/// are the errors the service answers as retryable. Any other is final: a retry of the same
/// request cannot change it, as for `Unusable`, a part that answers the same way each time.
pub fn passing(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Busy
            | AppError::Unavailable
            | AppError::Unfinished
            | AppError::LookupTooSlow
            | AppError::Source(
                SourceProblem::Wait(..) | SourceProblem::GatewayPage | SourceProblem::BotCheck(_)
            )
    )
}

/// What a launch that failed for a passing reason waits out, as far as the step that failed
/// tells: its agent host, GitLab, or ReviewQ itself being busy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    Host(HostProvider),
    GitLab,
    ReviewQ,
}

/// A launch's preparation that failed with `error` at a step that waits on `on`.
pub struct Blocked {
    pub error: AppError,
    pub on: Cause,
}

type Key = (ActorScope, SubmissionId);

/// Where a launch is, from entering the line to its end.
#[derive(Clone)]
pub enum Stage {
    /// Waiting for a slot. Nothing is checked against the MR or saved yet. With a cause, it
    /// waits out a passing failure, its own or another launch's on the same host.
    Queued(Option<Cause>),
    /// Holding a slot: it is checked, saved as an attempt and started.
    Running,
    /// Withdrawn while it waited: it ends without running and leaves the line.
    Withdrawn,
    /// Ended. A failure is kept for `FAILURES_KEPT` later failures; nothing was saved then
    /// unless the store shows the attempt.
    Ended(Box<Result<LaunchStart, AppError>>),
}

struct Place {
    review: ReviewId,
    /// When it entered the line, in Unix milliseconds, as the store saved it.
    since_ms: i64,
    stage: watch::Sender<Stage>,
}

impl Place {
    /// Sets the waiting launch's cause, unless it no longer waits.
    fn waits_on(&self, cause: Option<Cause>) {
        self.stage.send_if_modified(|stage| match stage {
            Stage::Queued(now) if *now != cause => {
                *now = cause;
                true
            }
            _ => false,
        });
    }
}

/// Where a launch is in line and since when it has been there, in Unix milliseconds.
pub struct InLine {
    pub stage: Stage,
    pub since_ms: i64,
}

#[derive(Default)]
struct Places {
    known: HashMap<Key, Arc<Place>>,
    failed: VecDeque<(Key, Arc<Place>)>,
    /// Submissions withdrawn lately, which a later start of the same submission, such as a
    /// start the page sent before it withdrew it, does not bring back.
    withdrawn: VecDeque<Key>,
}

impl Places {
    fn withdraw(&mut self, key: Key) {
        if !self.withdrawn.contains(&key) {
            self.withdrawn.push_back(key);
        }
        while self.withdrawn.len() > FAILURES_KEPT {
            self.withdrawn.pop_front();
        }
    }
}

#[derive(Clone)]
pub struct LaunchLine {
    slots: Arc<Semaphore>,
    places: Arc<Mutex<Places>>,
    /// Held while a launch is saved in line and given its place, while an ended one leaves
    /// both, and while one is withdrawn, so a repeat either joins a launch with its saved
    /// place or starts anew after both are gone.
    door: Arc<tokio::sync::Mutex<()>>,
    /// True once the service is stopping. A launch that ends then keeps its saved place, so
    /// the next start enters it again, and one still waiting reads as queued until then.
    stopping: watch::Receiver<bool>,
    gates: Arc<Gates>,
}

/// A slot taken at once, the wait for one, already in line, a wait at the host's gate before
/// either, or none, from a line that refuses every launch.
enum Slot {
    Held(OwnedSemaphorePermit),
    Waiting(Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>),
    Gate,
    Closed,
}

impl Slot {
    /// A slot from `slots`, asked for now, so launches take slots in the order they ask.
    fn ask(slots: &Arc<Semaphore>) -> Self {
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
    stage: watch::Receiver<Stage>,
    since_ms: i64,
    own: bool,
}

impl LaunchLine {
    /// A line of `SLOTS`, or, when `open` is false, one that refuses every launch at once.
    /// `stopping` turns true when the service begins to stop, before its store closes.
    pub fn new(open: bool, stopping: watch::Receiver<bool>) -> Self {
        let slots = Arc::new(Semaphore::new(SLOTS));
        if !open {
            slots.close();
        }
        Self {
            gates: Arc::new(Gates::new(slots.clone())),
            slots,
            places: Arc::default(),
            door: Arc::default(),
            stopping,
        }
    }

    /// A slot free now, for work that runs only when no launch waits.
    pub fn try_slot(&self) -> Option<SemaphorePermit<'_>> {
        self.slots.try_acquire().ok()
    }

    /// Whether the service began to stop.
    pub fn stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    /// What `work` gives, or `None` once the service begins to stop first.
    pub async fn unless_stopping<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        unless_stopping(&mut self.stopping.clone(), work).await
    }

    /// Where the launch `submission` of `actor` for `review` is, if it is in line or ended
    /// unsaved while the service runs.
    pub fn stage(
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
    /// `prepare` makes in line, and runs it on `host`, whose kind is `provider`, to a recorded
    /// end, in a task of its own: it waits for a slot, in the order launches entered, for up
    /// to a day. Only with the slot is it prepared and claimed, so it is checked against the
    /// MR as it is when it runs and its creation time is when it began to run. A caller that
    /// stops waiting leaves it to run. A repeat of the same request while it has not ended
    /// joins it and starts nothing; one with another request is the store's `Conflict`; one
    /// after an unsaved end starts it again, unless it was withdrawn. Closed slots refuse it
    /// with nothing saved. `prepare` is called for each try, so one after a passing failure
    /// checks the MR again.
    pub async fn enter<F>(
        &self,
        store: Arc<dyn LaunchStore>,
        host: Arc<dyn NativeLauncher>,
        provider: HostProvider,
        actor: Actor,
        request: LaunchRequest,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, AppError>
    where
        F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
    {
        // Saved and placed in a task of its own: the save goes on once sent, so a caller that
        // stops waiting must not leave a launch saved in line with no place in it.
        let line = self.clone();
        let launch = task::Launch {
            store,
            host,
            provider,
            actor,
            request,
        };
        tokio::spawn(async move { line.admit(launch, prepare).await })
            .await
            .map_err(|_| AppError::Internal)?
    }

    async fn admit<F>(
        self,
        launch: task::Launch,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, AppError>
    where
        F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
    {
        let door = self.door.clone().lock_owned().await;
        if self.slots.is_closed() {
            return Err(AppError::Unavailable);
        }
        let key = (
            launch.actor.scope().clone(),
            launch.request.submission.clone(),
        );
        if self
            .places
            .lock()
            .map_err(|_| AppError::Internal)?
            .withdrawn
            .contains(&key)
        {
            return Err(AppError::Conflict);
        }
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
        drop(door);
        let end = End {
            places: self.places.clone(),
            key,
            place: Some(place.clone()),
        };
        tokio::spawn(task::run(self, launch, place, end, slot, prepare));
        Ok(entered)
    }

    /// Gives the launch `key` its place, or joins the one it has. Its slot is asked for here,
    /// under the lock, so launches take slots in the order they entered; one whose host's gate
    /// is closed waits there instead.
    fn place(&self, key: Key, launch: &task::Launch, since_ms: i64) -> Result<Placed, AppError> {
        let mut places = self.places.lock().map_err(|_| AppError::Internal)?;
        if let Some(place) = places.known.get(&key)
            && !matches!(*place.stage.borrow(), Stage::Ended(_))
        {
            return Ok(Placed::Joined(Entered {
                stage: place.stage.subscribe(),
                since_ms: place.since_ms,
                own: false,
            }));
        }
        let held = self.gates.cause(launch.provider);
        let slot = match held {
            Some(_) => Slot::Gate,
            None => match Slot::ask(&self.slots) {
                Slot::Closed => return Err(AppError::Unavailable),
                slot => slot,
            },
        };
        let own = matches!(slot, Slot::Held(_));
        let (stage, receiver) = watch::channel(if own {
            Stage::Running
        } else {
            Stage::Queued(held)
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
    /// it leaves the line and the store's saved line, and a later start of the same
    /// submission is refused. One holding a slot, saved as an attempt, or ended is the
    /// `Conflict` its receipt explains; one never seen is `NotFound`.
    pub async fn withdraw(
        &self,
        store: &dyn LaunchStore,
        actor: &Actor,
        review: &ReviewId,
        submission: &SubmissionId,
    ) -> Result<(), AppError> {
        let _door = self.door.lock().await;
        let key = (actor.scope().clone(), submission.clone());
        let found = {
            let mut places = self.places.lock().map_err(|_| AppError::Internal)?;
            match places.known.get(&key).cloned() {
                Some(place) if &place.review != review => return Err(AppError::NotFound),
                Some(place) => {
                    // The one point a waiting launch is withdrawn or starts, so a slot given
                    // at the same moment either runs it or finds it withdrawn.
                    let withdrawn = place.stage.send_if_modified(|stage| {
                        let waiting = matches!(stage, Stage::Queued(_));
                        if waiting {
                            *stage = Stage::Withdrawn;
                        }
                        waiting
                    });
                    if !withdrawn {
                        return Err(AppError::Conflict);
                    }
                    remove(&mut places.known, &key, &place);
                    places.withdraw(key.clone());
                    true
                }
                None => false,
            }
        };
        if !found {
            match store
                .launch_record(actor.clone(), Some(review.clone()), submission.clone())
                .await?
            {
                LaunchRecord::Saved(_) => return Err(AppError::Conflict),
                // Saved in line and not entered again yet, as at startup.
                LaunchRecord::Queued(_) => {}
                _ => {
                    self.places
                        .lock()
                        .map_err(|_| AppError::Internal)?
                        .withdraw(key);
                    return Err(AppError::NotFound);
                }
            }
            self.places
                .lock()
                .map_err(|_| AppError::Internal)?
                .withdraw(key);
        }
        store
            .dequeue_launch(actor.clone(), submission.clone())
            .await?;
        eprintln!("Launch {submission} was withdrawn from the line before it started.");
        Ok(())
    }
}

enum Placed {
    Joined(Entered),
    New(Arc<Place>, Slot, Entered),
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

/// How long until a launch that entered the line at `since_ms` has waited its longest.
fn left_to_wait(since_ms: i64) -> Duration {
    let left = since_ms.saturating_add(LONGEST_WAIT_MS) - now_ms();
    Duration::from_millis(u64::try_from(left).unwrap_or(0))
}

/// Ends a launch's place: a saved end leaves the line, since the store answers for it from
/// then on; an unsaved one stays among the last failures. A task that never finished, such as
/// one that panicked or one stopped at shutdown, ends as `Internal`, so no caller waits for it
/// forever, and stays in the saved line for the next start.
struct End {
    places: Arc<Mutex<Places>>,
    key: Key,
    place: Option<Arc<Place>>,
}

impl End {
    /// Starts the launch with its slot, unless it was withdrawn: the one point that decides.
    /// One placed with a slot reads as running already.
    fn start(&self) -> bool {
        self.place.as_ref().is_some_and(|place| {
            let mut started = false;
            place.stage.send_if_modified(|stage| match stage {
                Stage::Queued(_) => {
                    *stage = Stage::Running;
                    started = true;
                    true
                }
                Stage::Running => {
                    started = true;
                    false
                }
                _ => false,
            });
            started
        })
    }

    /// Back in line, waiting out `cause`.
    fn queued(&self, cause: Option<Cause>) {
        if let Some(place) = &self.place {
            place.stage.send_if_modified(|stage| {
                let running = matches!(stage, Stage::Running);
                if running {
                    *stage = Stage::Queued(cause);
                }
                running
            });
        }
    }

    /// Leaves the place as it is: withdrawn, or waiting while the service stops, where it
    /// reads as queued until the next start enters it again.
    fn keep(mut self, cause: Option<Cause>) {
        if let Some(place) = self.place.take() {
            place.stage.send_if_modified(|stage| {
                let running = matches!(stage, Stage::Running);
                if running {
                    *stage = Stage::Queued(cause);
                }
                running
            });
        }
    }

    fn finish(mut self, result: Result<LaunchStart, AppError>) {
        self.settle(result);
    }

    fn settle(&mut self, result: Result<LaunchStart, AppError>) {
        let Some(place) = self.place.take() else {
            return;
        };
        let failed = result.is_err();
        place.stage.send_replace(Stage::Ended(Box::new(result)));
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
        self.settle(Err(AppError::Internal));
    }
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

impl Entered {
    /// Whether this caller started the launch and it holds a slot now, so waiting for its end
    /// is waiting for its work rather than for its turn.
    pub fn own(&self) -> bool {
        self.own
    }

    /// Where the launch is now.
    pub fn stage(&self) -> Stage {
        self.stage.borrow().clone()
    }

    /// When the launch entered the line, in Unix milliseconds.
    pub fn since_ms(&self) -> i64 {
        self.since_ms
    }

    /// How the launch ended; one withdrawn meanwhile is `NotFound`, as nothing of it is left.
    pub async fn ended(mut self) -> Result<LaunchStart, AppError> {
        self.watch(false).await.unwrap_or(Err(AppError::NotFound))
    }

    /// How the launch ended, or `None` once it is back in line after it held a slot, or
    /// withdrawn: a launch that waits out a passing failure is not waited for.
    pub async fn settled(mut self) -> Option<Result<LaunchStart, AppError>> {
        self.watch(true).await
    }

    async fn watch(&mut self, requeued: bool) -> Option<Result<LaunchStart, AppError>> {
        let mut ran = false;
        loop {
            match &*self.stage.borrow_and_update() {
                Stage::Ended(result) => return Some((**result).clone()),
                Stage::Running => ran = true,
                Stage::Withdrawn => return None,
                Stage::Queued(_) if ran && requeued => return None,
                Stage::Queued(_) => {}
            }
            if self.stage.changed().await.is_err() {
                return Some(match &*self.stage.borrow() {
                    Stage::Ended(result) => (**result).clone(),
                    _ => Err(AppError::Internal),
                });
            }
        }
    }
}
