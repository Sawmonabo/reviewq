//! The line of launches: every launch waits here, in arrival order, for one of `SLOTS`, and
//! the service alone paces them. A launch is never refused for waiting, and a repeat of a
//! launch still in line joins it instead of starting another. Each launch is saved in the
//! store's line before it waits and leaves it only at its end, so a restart enters it again.
//! A launch that fails for a passing reason before anything reached the host never ends for
//! it: it gives its slot back, waits, and asks for one again, for as long as it takes.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use reviewq_domain::identity::{ReviewId, SubmissionId};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use tokio::sync::{SemaphorePermit, watch};

use super::{
    LaunchClaim, LaunchInput, LaunchRequest, LaunchStart, LaunchStore, NativeLauncher, run_launch,
};
use crate::access::{Actor, ActorScope, AppError, SourceProblem};

/// How many launches run at once. A Codex launch holds its slot until ReviewQ's tools
/// connected in its new conversation, so ReviewQ's own launches have at most this many new
/// MCP connections in progress at any moment, Codex's handshake retries included: below the
/// ten brand-new IPv4 loopback connections in one instant that WSL was measured to accept,
/// with two left for sessions already running. A Claude launch shares the line because each
/// starts a `claude --bg` process that must acknowledge within ten seconds, a bound that
/// dozens of processes starting together on one machine could break.
pub(super) const SLOTS: usize = 8;

/// How many launches that ended unsaved are remembered, so a later read can say why.
const FAILURES_KEPT: usize = 256;

/// How long a launch that failed for a passing reason first waits before it asks for a slot
/// again; each later wait doubles, up to `LAST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_secs(2);
const LAST_PAUSE: Duration = Duration::from_secs(60);

/// Whether a launch that failed with `error` before anything reached the host can start if it
/// tries again unchanged: ReviewQ, the host or GitLab was busy or unreachable for now. These
/// are the errors the service answers as retryable. Any other is final: a retry of the same
/// request cannot change it.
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

type Key = (ActorScope, SubmissionId);

/// How a try of a launch failed: before anything reached the host, so trying again cannot
/// start it twice, or after, when only its saved attempt can tell.
enum Failure {
    Unstarted(AppError),
    Reached(AppError),
}

impl Failure {
    fn error(self) -> AppError {
        match self {
            Self::Unstarted(error) | Self::Reached(error) => error,
        }
    }
}

/// Where a launch is, from entering the line to its end.
#[derive(Clone)]
pub enum Stage {
    /// Waiting for a slot. Nothing is checked against the MR or saved yet.
    Queued,
    /// Holding a slot: it is checked, saved as an attempt and started.
    Running,
    /// Ended. A failure is kept for `FAILURES_KEPT` later failures; nothing was saved then
    /// unless the store shows the attempt. A launch that waits to try again after a passing
    /// failure is `Queued` meanwhile: that never ends it.
    Ended(Box<Result<LaunchStart, AppError>>),
}

struct Place {
    review: ReviewId,
    /// When it entered the line, in Unix milliseconds, as the store saved it.
    since_ms: i64,
    stage: watch::Sender<Stage>,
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
}

#[derive(Clone)]
pub struct LaunchLine {
    slots: Arc<Semaphore>,
    places: Arc<Mutex<Places>>,
    /// Held while a launch is saved in line and given its place, and while an ended one
    /// leaves both, so a repeat either joins a launch with its saved place or starts anew
    /// after both are gone.
    door: Arc<tokio::sync::Mutex<()>>,
    /// True once the service is stopping. A launch that ends then keeps its saved place, so
    /// the next start enters it again, and one still waiting for a slot ends at once.
    stopping: watch::Receiver<bool>,
}

/// A slot taken at once, or the wait for one, already in line.
enum Slot {
    Held(OwnedSemaphorePermit),
    Waiting(Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>),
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
    /// `prepare` makes in line, and runs it on `host` to a recorded end, in a task of its own:
    /// it waits for a slot, in the order launches entered and with no deadline, since every
    /// launch ahead holds its slot only through steps that each end by their own bounds. Only
    /// with the slot is it prepared and claimed, so it is checked against the MR as it is when
    /// it runs and its creation time is when it began to run. A caller that stops waiting
    /// leaves it to run. A repeat of the same request while it has not ended joins it and
    /// starts nothing; one with another request is the store's `Conflict`; one after an
    /// unsaved end starts it again. Closed slots refuse it with nothing saved. `prepare` is
    /// called for each try, so one after a passing failure checks the MR again.
    pub async fn enter<F>(
        &self,
        store: Arc<dyn LaunchStore>,
        host: Arc<dyn NativeLauncher>,
        actor: Actor,
        request: LaunchRequest,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, AppError>
    where
        F: Future<Output = Result<LaunchInput, AppError>> + Send + 'static,
    {
        // Saved and placed in a task of its own: the save goes on once sent, so a caller that
        // stops waiting must not leave a launch saved in line with no place in it.
        let line = self.clone();
        tokio::spawn(async move { line.admit(store, host, actor, request, prepare).await })
            .await
            .map_err(|_| AppError::Internal)?
    }

    async fn admit<F>(
        self,
        store: Arc<dyn LaunchStore>,
        host: Arc<dyn NativeLauncher>,
        actor: Actor,
        request: LaunchRequest,
        prepare: impl Fn() -> F + Send + Sync + 'static,
    ) -> Result<Entered, AppError>
    where
        F: Future<Output = Result<LaunchInput, AppError>> + Send + 'static,
    {
        let door = self.door.clone().lock_owned().await;
        if self.slots.is_closed() {
            return Err(AppError::Unavailable);
        }
        let since_ms = store.queue_launch(actor.clone(), request.clone()).await?;
        let key = (actor.scope().clone(), request.submission.clone());
        let (place, slot, entered) = match self.place(key.clone(), &request.review, since_ms) {
            Ok(Placed::Joined(entered)) => return Ok(entered),
            Ok(Placed::New(place, slot, entered)) => (place, slot, entered),
            Err(error) => {
                store.dequeue_launch(actor, request.submission).await?;
                return Err(error);
            }
        };
        drop(door);
        let end = End {
            places: self.places.clone(),
            key,
            place: Some(place),
        };
        let (door, slots, mut stopping) =
            (self.door.clone(), self.slots.clone(), self.stopping.clone());
        tokio::spawn(async move {
            let LaunchRequest {
                submission, digest, ..
            } = request;
            let (mut slot, mut pause, mut waited) = (slot, FIRST_PAUSE, false);
            let result = loop {
                let (claimer, claimed) = (actor.clone(), submission.clone());
                let (launch_store, host) = (store.clone(), host.clone());
                let prepared = prepare();
                let result = run(slot, &end, &mut stopping, async move {
                    let input = prepared.await.map_err(Failure::Unstarted)?;
                    let claim = launch_store
                        .claim_launch(claimer.clone(), input.clone(), claimed, digest)
                        .await
                        .map_err(Failure::Unstarted)?;
                    Ok(match claim {
                        LaunchClaim::Existing(found) => LaunchStart::Existing(*found),
                        LaunchClaim::Admitted { id, created_at_ms } => LaunchStart::Finished(
                            run_launch(launch_store, host, claimer, id, created_at_ms, input)
                                .await
                                // `Busy` is how it answers an attempt the host never started,
                                // which it withdrew; any other failure may have reached it.
                                .map_err(|error| match error {
                                    AppError::Busy => Failure::Unstarted(error),
                                    error => Failure::Reached(error),
                                })?,
                        ),
                    })
                })
                .await;
                // A passing failure before the host saved nothing, so the launch gives its slot
                // back, waits, and asks for one again behind the launches in line, still in
                // line itself, until it gets going or the service stops.
                let error = match result {
                    Err(Failure::Unstarted(error)) if passing(&error) && !*stopping.borrow() => {
                        error
                    }
                    result => break result.map_err(Failure::error),
                };
                if !waited {
                    eprintln!(
                        "Launch {submission} could not start yet ({error}); it waits in line and tries again by itself."
                    );
                    waited = true;
                }
                end.queued();
                if unless_stopping(&mut stopping, tokio::time::sleep(pause))
                    .await
                    .is_none()
                {
                    break Err(error);
                }
                pause = (pause * 2).min(LAST_PAUSE);
                slot = Slot::Waiting(Box::pin(slots.clone().acquire_owned()));
            };
            if waited && !*stopping.borrow() {
                eprintln!("Launch {submission} no longer waits.");
            }
            // The line's record changes first and the saved line second, so a read that
            // misses the attempt finds the launch in one of them. A launch that ends while the
            // service stops keeps its saved place, for the next start to enter it again.
            let _door = door.lock().await;
            end.finish(result);
            if *stopping.borrow() {
                return;
            }
            if store
                .dequeue_launch(actor, submission.clone())
                .await
                .is_err()
            {
                eprintln!(
                    "Launch {submission} ended but stays in ReviewQ's saved line; the next start enters it again."
                );
            }
        });
        Ok(entered)
    }

    /// Gives the launch `key` of `review` its place, or joins the one it has. Its slot is
    /// asked for here, under the lock, so launches take slots in the order they entered.
    fn place(&self, key: Key, review: &ReviewId, since_ms: i64) -> Result<Placed, AppError> {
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
        let mut waiting = Box::pin(self.slots.clone().acquire_owned());
        let slot = match waiting
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(Ok(slot)) => Slot::Held(slot),
            Poll::Ready(Err(_)) => return Err(AppError::Unavailable),
            Poll::Pending => Slot::Waiting(waiting),
        };
        let own = matches!(slot, Slot::Held(_));
        let (stage, receiver) = watch::channel(if own { Stage::Running } else { Stage::Queued });
        let place = Arc::new(Place {
            review: review.clone(),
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
}

enum Placed {
    Joined(Entered),
    New(Arc<Place>, Slot, Entered),
}

/// Waits for its slot unless `slot` already holds one, then runs `launch` holding it. A
/// launch still waiting when the service begins to stop ends `Unavailable` without running.
async fn run(
    slot: Slot,
    end: &End,
    stopping: &mut watch::Receiver<bool>,
    launch: impl Future<Output = Result<LaunchStart, Failure>>,
) -> Result<LaunchStart, Failure> {
    let unstarted = || Failure::Unstarted(AppError::Unavailable);
    let _slot = match slot {
        Slot::Held(slot) => slot,
        Slot::Waiting(waiting) => unless_stopping(stopping, waiting)
            .await
            .ok_or_else(unstarted)?
            .map_err(|_| unstarted())?,
    };
    end.running();
    launch.await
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
    fn running(&self) {
        if let Some(place) = &self.place {
            place.stage.send_replace(Stage::Running);
        }
    }

    /// Back in line, waiting to try again.
    fn queued(&self) {
        if let Some(place) = &self.place {
            place.stage.send_replace(Stage::Queued);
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

    /// How the launch ended.
    pub async fn ended(mut self) -> Result<LaunchStart, AppError> {
        loop {
            if let Stage::Ended(result) = &*self.stage.borrow_and_update() {
                return (**result).clone();
            }
            if self.stage.changed().await.is_err() {
                return match &*self.stage.borrow() {
                    Stage::Ended(result) => (**result).clone(),
                    _ => Err(AppError::Internal),
                };
            }
        }
    }
}
