//! One circuit breaker per agent host, so a host or the Git host that fails for a passing reason
//! costs one try per wait, however many launches wait. A launch of the host that fails so
//! opens its breaker: the host's launches wait there, holding no slot, ordered by how often
//! each failed and then by when it entered the line. When the wait ends the first one ready
//! tries alone; if it gets past the failure, every launch goes on in order, and otherwise the
//! wait doubles, from `FIRST_PAUSE` to `LAST_PAUSE`. A launch that failed waits its own pause too, from
//! `FIRST_PAUSE` doubling to `LAST_PAUSE`, before it is ready again, and one that failed less
//! often tries first, after at most `FIRST_PAUSE`: so a launch that keeps failing by itself,
//! as for its own merge request, holds the others back for one short wait each time it fails,
//! while an outage that fails every launch still costs one try per wait. The other host's
//! launches are not held.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reviewq_protocol::ids::ProviderId;
use reviewq_utils::text::with_full_stop;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::Instant;

use super::queue::{Place, Slot, WaitCause};
use crate::Error;

const FIRST_PAUSE: Duration = Duration::from_secs(2);
const LAST_PAUSE: Duration = Duration::from_secs(60);

/// The agents' breakers by agent ID, each made closed when a launch of its agent first
/// enters the line.
pub(super) struct CircuitBreakers {
    slots: Arc<Semaphore>,
    by_agent: Mutex<HashMap<ProviderId, Arc<CircuitBreaker>>>,
}

impl CircuitBreakers {
    pub(super) fn new(slots: Arc<Semaphore>) -> Self {
        Self {
            slots,
            by_agent: Mutex::default(),
        }
    }

    /// The breaker of the agent `host`, made with `name` as what it logs the agent by, or else
    /// its ID.
    pub(super) fn breaker(
        &self,
        host: &ProviderId,
        name: Option<&'static str>,
    ) -> Arc<CircuitBreaker> {
        let mut breakers = self
            .by_agent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(breaker) = breakers.get(host) {
            return breaker.clone();
        }
        let breaker = Arc::new(CircuitBreaker {
            slots: self.slots.clone(),
            name: name.map_or_else(|| Cow::Owned(host.to_string()), Cow::Borrowed),
            state: Mutex::default(),
        });
        breakers.insert(host.clone(), breaker.clone());
        breaker
    }

    /// What the breaker of `host` waits out while it is open.
    pub(super) fn cause(&self, host: &ProviderId) -> Option<WaitCause> {
        let breakers = self
            .by_agent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        breakers.get(host).and_then(|breaker| breaker.cause())
    }
}

pub(super) struct CircuitBreaker {
    slots: Arc<Semaphore>,
    /// The agent's name in what the breaker logs.
    name: Cow<'static, str>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: Option<Closed>,
    /// Counts each closing and opening, so a timer or a probe of an earlier closing does
    /// nothing.
    episode: u64,
    /// Counts each wait set, so only the timer of the latest one lets a launch try.
    timers: u64,
    /// Breaks ties between launches that entered the line in the same millisecond.
    arrivals: u64,
}

struct Closed {
    cause: WaitCause,
    pause: Duration,
    /// When the current wait ends.
    due: Instant,
    /// How often the launch whose failure set the current wait had failed before it: one
    /// that failed less often is let try after at most `FIRST_PAUSE`.
    set_by: u32,
    /// One launch is trying.
    probing: bool,
    /// By how often each failed, when it entered the line, and arrival.
    waiting: BTreeMap<(u32, i64, u64), Waiter>,
}

struct Waiter {
    go: oneshot::Sender<Go>,
    place: Arc<Place>,
    /// When its own pause after its last failure ends.
    ready: Instant,
}

/// A launch let through the breaker: its slot, asked for in order, and whether it tries alone.
/// A launch whose own pause has not ended gets `Slot::Breaker`, to wait it out and come back.
pub(super) struct Go {
    pub(super) slot: Slot,
    pub(super) probe: Option<Probe>,
}

/// The one launch trying while its breaker is open. Dropped without a report, as when it is
/// withdrawn, its wait ends, or it ends for a reason that says nothing of the failure, it lets
/// the next launch try at once.
pub(super) struct Probe {
    breaker: Arc<CircuitBreaker>,
    episode: u64,
    reported: bool,
}

impl Drop for Probe {
    fn drop(&mut self) {
        if !self.reported {
            self.breaker.lost(self.episode);
        }
    }
}

impl CircuitBreaker {
    pub(super) fn cause(&self) -> Option<WaitCause> {
        let state = self.state.lock().ok()?;
        state.closed.as_ref().map(|closed| closed.cause.clone())
    }

    /// Puts the launch at `place`, which entered the line at `since_ms` and failed `failures`
    /// times in a row, its own pause ending at `ready`, in line at the breaker while it is
    /// open, and answers when it goes on; `None` while the breaker is closed.
    pub(super) fn wait(
        self: &Arc<Self>,
        failures: u32,
        ready: Instant,
        since_ms: i64,
        place: &Arc<Place>,
    ) -> Option<oneshot::Receiver<Go>> {
        let mut state = self.state.lock().ok()?;
        state.arrivals += 1;
        let arrival = state.arrivals;
        let closed = state.closed.as_mut()?;
        let (go, gone) = oneshot::channel();
        place.waits_on(Some(closed.cause.clone()));
        closed.waiting.insert(
            (failures, since_ms, arrival),
            Waiter {
                go,
                place: place.clone(),
                ready,
            },
        );
        // One that failed less often than the launch that set the wait may be held by that
        // launch's own trouble, so it tries soon.
        let soon = Instant::now() + FIRST_PAUSE;
        if !closed.probing && failures < closed.set_by && soon < closed.due {
            closed.set_by = failures;
            self.arm(&mut state, FIRST_PAUSE);
        }
        Some(gone)
    }

    /// A launch of this host that had failed `failures` times in a row failed again for a
    /// passing reason, `error`, at a step that waits on `cause`: the breaker opens, or, after
    /// its probe failed, waits twice as long, unless a launch that failed less often waits.
    pub(super) fn failed(
        self: &Arc<Self>,
        probe: Option<Probe>,
        failures: u32,
        cause: WaitCause,
        error: &Error,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let episode = state.episode;
        let probed = probe.is_some_and(|mut probe| {
            probe.reported = true;
            probe.episode == episode
        });
        let pause = match state.closed.as_mut() {
            Some(closed) if probed => {
                closed.probing = false;
                for waiter in closed.waiting.values() {
                    waiter.place.waits_on(Some(cause.clone()));
                }
                closed.cause = cause;
                let fresher = closed.waiting.keys().map(|key| key.0).min();
                match fresher {
                    Some(fresher) if fresher < failures => {
                        closed.set_by = fresher;
                        FIRST_PAUSE
                    }
                    _ => {
                        closed.pause = (closed.pause * 2).min(LAST_PAUSE);
                        closed.set_by = failures;
                        closed.pause
                    }
                }
            }
            // A launch that began before the breaker opened adds no wait.
            Some(_) => return,
            None => {
                state.episode += 1;
                state.closed = Some(Closed {
                    cause,
                    pause: FIRST_PAUSE,
                    due: Instant::now() + FIRST_PAUSE,
                    set_by: failures,
                    probing: false,
                    waiting: BTreeMap::new(),
                });
                eprintln!(
                    "{} launches wait. {} One tries again by itself, and the rest follow once it gets going.",
                    self.name,
                    with_full_stop(&error.to_string())
                );
                FIRST_PAUSE
            }
        };
        self.arm(&mut state, pause);
    }

    /// A launch of this host got past where a failure would hold it: the breaker closes, and
    /// every launch waiting there goes on in order.
    pub(super) fn passed(&self, probe: Option<Probe>) {
        if let Some(mut probe) = probe {
            probe.reported = true;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed.is_some() {
            eprintln!("{} launches go on.", self.name);
            self.open(&mut state);
        }
    }

    fn open(&self, state: &mut State) {
        state.episode += 1;
        let Some(closed) = state.closed.take() else {
            return;
        };
        let now = Instant::now();
        for waiter in closed.waiting.into_values() {
            let slot = if waiter.ready <= now {
                waiter.place.waits_on(None);
                Slot::ask(&self.slots)
            } else {
                Slot::Breaker
            };
            // One that stopped waiting meanwhile gives its turn back by dropping it.
            let _ = waiter.go.send(Go { slot, probe: None });
        }
    }

    /// Lets the first launch ready try once `pause` passed, unless a later wait replaces it.
    fn arm(self: &Arc<Self>, state: &mut State, pause: Duration) {
        state.timers += 1;
        let (breaker, episode, timer) = (self.clone(), state.episode, state.timers);
        if let Some(closed) = state.closed.as_mut() {
            closed.due = Instant::now() + pause;
        }
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            let current = breaker
                .state
                .lock()
                .is_ok_and(|state| state.timers == timer);
            if current {
                breaker.release_probe(episode);
            }
        });
    }

    /// The wait of `episode` ended: the first launch ready tries alone, the breaker waits for
    /// the first one's own pause when none is ready, and it closes when none waits.
    fn release_probe(self: &Arc<Self>, episode: u64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.episode != episode {
            return;
        }
        loop {
            let Some(closed) = state.closed.as_mut() else {
                return;
            };
            if closed.probing {
                return;
            }
            if closed.waiting.is_empty() {
                self.open(&mut state);
                return;
            }
            let now = Instant::now();
            let first = closed
                .waiting
                .iter()
                .find(|(_, waiter)| waiter.ready <= now)
                .map(|(key, _)| *key);
            let Some(key) = first else {
                let ready = closed.waiting.values().map(|waiter| waiter.ready).min();
                let pause = ready.map_or(FIRST_PAUSE, |ready| ready - now);
                self.arm(&mut state, pause);
                return;
            };
            let Some(waiter) = closed.waiting.remove(&key) else {
                return;
            };
            let go = Go {
                slot: Slot::ask(&self.slots),
                probe: Some(Probe {
                    breaker: self.clone(),
                    episode,
                    reported: false,
                }),
            };
            match waiter.go.send(go) {
                Ok(()) => {
                    closed.probing = true;
                    return;
                }
                // Gone meanwhile, so the next one tries; its probe must not report it lost.
                Err(Go { probe, .. }) => {
                    if let Some(mut probe) = probe {
                        probe.reported = true;
                    }
                }
            }
        }
    }

    /// The probe of `episode` stopped without a report: the next launch tries at once.
    fn lost(self: &Arc<Self>, episode: u64) {
        {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let current = state.episode == episode;
            match state.closed.as_mut() {
                Some(closed) if current => closed.probing = false,
                _ => return,
            }
        }
        self.release_probe(episode);
    }
}

/// How long a launch that failed `failures` times in a row waits before it is ready again.
pub(super) fn own_pause(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(5);
    (FIRST_PAUSE * 2_u32.pow(doublings)).min(LAST_PAUSE)
}
