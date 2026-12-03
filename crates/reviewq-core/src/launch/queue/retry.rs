//! One launch's task, from its place in line to its end: it waits for a slot, and at its
//! host's circuit breaker while that is open, then tries; a passing failure before anything
//! reached the host sends it back to the breaker, where it also waits its own pause before it tries
//! again. Every wait ends early when the service stops, the launch is withdrawn, or it has
//! waited a day. A start handed to the settling task at its launcher's cut gives its slot
//! back and waits for the settling task's verdict.

use std::sync::Arc;
use std::task::Poll;

use reviewq_protocol::ids::ProviderId;
use reviewq_utils::text::with_full_stop;
use tokio::sync::{OwnedSemaphorePermit, oneshot, watch};
use tokio::time::Instant;

use super::pending::LaunchRequest;
use super::{
    Blocked, End, LaunchQueue, LaunchQueueState, LaunchStore, Place, Slot, WaitCause, left_to_wait,
};
use crate::Error;
use crate::actor::Actor;
use crate::launch::LaunchInput;
use crate::launch::attempts::LaunchClaim;
use crate::launch::circuit_breaker::{CircuitBreaker, Probe, own_pause};
use crate::launch::progress::{LaunchStart, LaunchVerdict, Ran, run_launch};
use crate::providers::agents::provider::AgentProvider;

/// What a launch runs with.
pub(super) struct Launch {
    pub(super) store: Arc<dyn LaunchStore>,
    pub(super) agent: Arc<dyn AgentProvider>,
    pub(super) provider: ProviderId,
    pub(super) actor: Actor,
    pub(super) request: LaunchRequest,
}

/// How a try of a launch failed: before anything reached the host, so trying again cannot
/// start it twice; after, when only its saved attempt can tell; or not at all, since the
/// service began to stop before it was claimed.
enum Failure {
    Unstarted(Blocked),
    Reached(Error),
    Stopped,
}

/// How a launch's task left it.
enum Outcome {
    Ended(Box<Result<LaunchStart, Error>>),
    Withdrawn,
    /// Not started while the service stops, waiting out this cause if any: it keeps its saved
    /// place for the next start.
    Stopped(Option<WaitCause>),
}

/// How a try that reached its host's start left the launch: ended, or with the settling task.
enum Tried {
    Start(Box<LaunchStart>),
    Handed(oneshot::Receiver<LaunchVerdict>),
}

/// Why a wait ended before what it waited for.
enum Halt {
    Stopping,
    Withdrawn,
    Expired,
}

impl Halt {
    fn outcome(self, cause: Option<WaitCause>) -> Outcome {
        match self {
            Self::Stopping => Outcome::Stopped(cause),
            Self::Withdrawn => Outcome::Withdrawn,
            Self::Expired => Outcome::Ended(Box::new(Err(Error::NotStartedInTime))),
        }
    }
}

/// What ends a launch's waits early.
struct Watch {
    stopping: watch::Receiver<bool>,
    stage: watch::Receiver<LaunchQueueState>,
    expires: Instant,
}

impl Watch {
    /// What `work` gives, unless the service stops, the launch is withdrawn or its longest
    /// wait ends first. A sender gone never counts as either of the first two.
    async fn hold<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Halt> {
        let Self {
            stopping,
            stage,
            expires,
        } = self;
        let mut work = std::pin::pin!(work);
        let mut stopped = std::pin::pin!(async {
            if stopping.wait_for(|stopping| *stopping).await.is_err() {
                std::future::pending::<()>().await;
            }
        });
        let mut withdrawn = std::pin::pin!(async {
            let found = stage.wait_for(|stage| matches!(stage, LaunchQueueState::Withdrawn));
            if found.await.is_err() {
                std::future::pending::<()>().await;
            }
        });
        let mut expired = std::pin::pin!(tokio::time::sleep_until(*expires));
        std::future::poll_fn(|context| {
            if let Poll::Ready(value) = work.as_mut().poll(context) {
                return Poll::Ready(Ok(value));
            }
            if stopped.as_mut().poll(context).is_ready() {
                return Poll::Ready(Err(Halt::Stopping));
            }
            if withdrawn.as_mut().poll(context).is_ready() {
                return Poll::Ready(Err(Halt::Withdrawn));
            }
            expired.as_mut().poll(context).map(|()| Err(Halt::Expired))
        })
        .await
    }
}

/// Runs the launch at `place` from `slot` to its end, and records that end.
pub(super) async fn run<F>(
    line: LaunchQueue,
    launch: Launch,
    place: Arc<Place>,
    end: End,
    slot: Slot,
    prepare: impl Fn() -> F + Send + Sync + 'static,
) where
    F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
{
    let submission = launch.request.submission.clone();
    let mut watch = Watch {
        stopping: line.stopping.clone(),
        stage: place.stage.subscribe(),
        expires: Instant::now() + left_to_wait(place.since_ms),
    };
    let (outcome, waited) = drive(&line, &launch, &place, &end, slot, &prepare, &mut watch).await;
    let result = match outcome {
        // Withdrawn, it left the line and the saved line already.
        Outcome::Withdrawn => return end.keep(None),
        Outcome::Stopped(cause) => return end.keep(cause),
        Outcome::Ended(result) => *result,
    };
    if matches!(result, Err(Error::NotStartedInTime)) {
        eprintln!("Launch {submission} did not start within a day, so it left the line.");
    } else if waited && !*line.stopping.borrow() {
        eprintln!("Launch {submission} no longer waits.");
    }
    // The line's record changes first and the saved line second, so a read that misses the
    // attempt finds the launch in one of them. A launch that ends while the service stops
    // keeps its saved place, for the next start to enter it again.
    let _entry_lock = line.entry_lock.lock().await;
    end.finish(result);
    if *line.stopping.borrow() {
        return;
    }
    if launch
        .store
        .dequeue_launch(launch.actor, submission.clone())
        .await
        .is_err()
    {
        eprintln!(
            "Launch {submission} ended but stays in ReviewQ's saved line; the next start enters it again."
        );
    }
}

/// Takes the launch through its waits and tries to its outcome, and says whether it ever
/// waited out a failure of its own.
async fn drive<F>(
    line: &LaunchQueue,
    launch: &Launch,
    place: &Arc<Place>,
    end: &End,
    mut slot: Slot,
    prepare: &(impl Fn() -> F + Send + Sync + 'static),
    watch: &mut Watch,
) -> (Outcome, bool)
where
    F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
{
    let breaker = line.breakers.breaker(&launch.provider, None);
    let (mut probe, mut cause, mut waited): (Option<Probe>, Option<WaitCause>, bool) =
        (None, None, false);
    // How often it failed in a row, and when its own pause after the last failure ends.
    let (mut failures, mut ready) = (0_u32, Instant::now());
    loop {
        let permit = match slot {
            Slot::Held(permit) => permit,
            Slot::Closed => return (Outcome::Ended(Box::new(Err(Error::Unavailable))), waited),
            Slot::Waiting(waiting) => match watch.hold(waiting).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => {
                    return (Outcome::Ended(Box::new(Err(Error::Unavailable))), waited);
                }
                Err(halt) => return (halt.outcome(cause), waited),
            },
            Slot::Breaker => {
                slot = match breaker.wait(failures, ready, place.since_ms, place) {
                    Some(go) => match watch.hold(go).await {
                        Ok(Ok(go)) => {
                            probe = go.probe;
                            go.slot
                        }
                        Ok(Err(_)) => Slot::ask(&line.slots),
                        Err(halt) => return (halt.outcome(cause), waited),
                    },
                    // The breaker is closed, but its own pause may not have ended.
                    None if Instant::now() < ready => {
                        match watch.hold(tokio::time::sleep_until(ready)).await {
                            Ok(()) => Slot::Breaker,
                            Err(halt) => return (halt.outcome(cause), waited),
                        }
                    }
                    None => {
                        place.waits_on(None);
                        Slot::ask(&line.slots)
                    }
                };
                continue;
            }
        };
        // While its host's breaker is open only the one let through tries; the others give
        // their slot back and read as queued again.
        if probe.is_none() && breaker.cause().is_some() {
            drop(permit);
            end.queued(None);
            slot = Slot::Breaker;
            continue;
        }
        if Instant::now() >= watch.expires {
            return (
                Outcome::Ended(Box::new(Err(Error::NotStartedInTime))),
                waited,
            );
        }
        if *watch.stopping.borrow() {
            return (Outcome::Stopped(cause), waited);
        }
        if !end.start() {
            return (Outcome::Withdrawn, waited);
        }
        let tried = match try_once(
            permit,
            launch,
            prepare,
            &watch.stopping,
            &breaker,
            &mut probe,
        )
        .await
        {
            Ok(Tried::Start(start)) => Ok(*start),
            // Handed over, it holds no slot while the settling task reads the agent's record.
            Ok(Tried::Handed(verdict)) => verdict_of(verdict, launch, &mut watch.stopping).await,
            Err(failure) => Err(failure),
        };
        let blocked = match tried {
            Err(Failure::Stopped) => return (Outcome::Stopped(cause), waited),
            Err(Failure::Unstarted(blocked)) if blocked.error.retryable() => blocked,
            result => {
                // Only a try that reached the host shows the failure gone; one that ended for
                // another reason lets the next launch try, as its probe is dropped.
                if matches!(
                    result,
                    Ok(LaunchStart::Finished(_)) | Err(Failure::Reached(_))
                ) {
                    breaker.passed(probe.take());
                }
                return (
                    Outcome::Ended(Box::new(result.map_err(|failure| match failure {
                        Failure::Unstarted(blocked) => blocked.error,
                        Failure::Reached(error) => error,
                        Failure::Stopped => Error::Unavailable,
                    }))),
                    waited,
                );
            }
        };
        // A passing failure before the host saved nothing, so the launch gives its slot back
        // and waits at its host's breaker, still in line, until it gets going.
        cause = Some(blocked.on.clone());
        if *watch.stopping.borrow() {
            return (Outcome::Stopped(cause), waited);
        }
        if !waited {
            eprintln!(
                "Launch {} could not start yet. {} It waits in line and tries again by itself.",
                launch.request.submission,
                with_full_stop(&blocked.error.to_string())
            );
            waited = true;
        }
        breaker.failed(probe.take(), failures, blocked.on, &blocked.error);
        failures = failures.saturating_add(1);
        ready = Instant::now() + own_pause(failures);
        end.queued(cause.clone());
        slot = Slot::Breaker;
    }
}

/// What the settling task decided of a launch handed to it: the end it recorded, or, on the
/// agent's refusal that ran nothing, a passing failure on the agent's host, which sends the
/// launch back to its host's breaker. A stop ends the wait.
async fn verdict_of(
    verdict: oneshot::Receiver<LaunchVerdict>,
    launch: &Launch,
    stopping: &mut watch::Receiver<bool>,
) -> Result<LaunchStart, Failure> {
    let stopped = async {
        if stopping.wait_for(|stopping| *stopping).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        verdict = verdict => match verdict {
            Ok(LaunchVerdict::Ended(receipt)) => Ok(LaunchStart::Finished(*receipt)),
            Ok(LaunchVerdict::Retry) => Err(Failure::Unstarted(Blocked {
                error: Error::Busy,
                on: WaitCause::Provider(launch.provider.clone()),
            })),
            Err(_) => Err(Failure::Stopped),
        },
        () = stopped => Err(Failure::Stopped),
    }
}

/// One try of the launch holding `slot`: prepared, claimed, and started on its host. Once it
/// is claimed it got past every step that waits on the Git host or ReviewQ, so a breaker open for
/// either closes then, rather than after the host's start, which can take a while. A start
/// handed to the settling task gives its slot back.
async fn try_once<F>(
    slot: OwnedSemaphorePermit,
    launch: &Launch,
    prepare: &(impl Fn() -> F + Send + Sync + 'static),
    stopping: &watch::Receiver<bool>,
    breaker: &CircuitBreaker,
    probe: &mut Option<Probe>,
) -> Result<Tried, Failure>
where
    F: Future<Output = Result<LaunchInput, Blocked>> + Send + 'static,
{
    let _slot = slot;
    let input = prepare().await.map_err(Failure::Unstarted)?;
    // A launch the service began to stop while it was prepared is not claimed.
    if *stopping.borrow() {
        return Err(Failure::Stopped);
    }
    let LaunchRequest {
        submission, digest, ..
    } = launch.request.clone();
    let claim = launch
        .store
        .claim_launch(launch.actor.clone(), input.clone(), submission, digest)
        .await
        .map_err(|error| {
            Failure::Unstarted(Blocked {
                error,
                on: WaitCause::ReviewQ,
            })
        })?;
    // Claimed, it got past the Git host and ReviewQ, but not the agent's host.
    if !matches!(breaker.cause(), Some(WaitCause::Provider(host)) if host == launch.provider) {
        breaker.passed(probe.take());
    }
    Ok(match claim {
        LaunchClaim::Existing(found) => Tried::Start(Box::new(LaunchStart::Existing(*found))),
        LaunchClaim::Admitted { id, created_at_ms } => {
            let (store, agent) = (launch.store.clone(), launch.agent.clone());
            match run_launch(store, agent, launch.actor.clone(), id, created_at_ms, input)
                .await
                // `Busy` is how it answers an attempt the host never started, which it
                // withdrew; any other failure may have reached it.
                .map_err(|error| match error {
                    Error::Busy => Failure::Unstarted(Blocked {
                        error,
                        on: WaitCause::Provider(launch.provider.clone()),
                    }),
                    error => Failure::Reached(error),
                })? {
                Ran::Finished(receipt) => Tried::Start(Box::new(LaunchStart::Finished(*receipt))),
                Ran::Handed(verdict) => Tried::Handed(verdict),
            }
        }
    })
}
