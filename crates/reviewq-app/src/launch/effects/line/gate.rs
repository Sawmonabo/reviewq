//! One gate per agent host, so a host or GitLab that fails for a passing reason costs one
//! try per wait, however many launches wait. A launch of the host that fails so closes its
//! gate: the host's launches wait there, in the order they entered the line, holding no slot.
//! When the wait ends the oldest tries alone; if it gets past the failure, every launch goes
//! on in order, and otherwise the wait doubles, from `FIRST_PAUSE` to `LAST_PAUSE`. The other
//! host's launches are not held.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reviewq_domain::session::HostProvider;
use tokio::sync::{Semaphore, oneshot};

use super::{Cause, Place, Slot};
use crate::access::AppError;

const FIRST_PAUSE: Duration = Duration::from_secs(2);
const LAST_PAUSE: Duration = Duration::from_secs(60);

pub(super) struct Gates {
    codex: Arc<Gate>,
    claude: Arc<Gate>,
}

impl Gates {
    pub(super) fn new(slots: Arc<Semaphore>) -> Self {
        let gate = |host| {
            Arc::new(Gate {
                slots: slots.clone(),
                host,
                state: Mutex::default(),
            })
        };
        Self {
            codex: gate(HostProvider::Codex),
            claude: gate(HostProvider::Claude),
        }
    }

    pub(super) fn of(&self, host: HostProvider) -> &Arc<Gate> {
        match host {
            HostProvider::Codex => &self.codex,
            HostProvider::Claude => &self.claude,
        }
    }

    /// What the gate of `host` waits out while it is closed.
    pub(super) fn cause(&self, host: HostProvider) -> Option<Cause> {
        self.of(host).cause()
    }
}

pub(super) struct Gate {
    slots: Arc<Semaphore>,
    host: HostProvider,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: Option<Closed>,
    /// Counts each closing and opening, so a timer or a probe of an earlier closing does
    /// nothing.
    episode: u64,
    /// Breaks ties between launches that entered the line in the same millisecond.
    arrivals: u64,
}

struct Closed {
    cause: Cause,
    pause: Duration,
    /// One launch is trying.
    probing: bool,
    waiting: BTreeMap<(i64, u64), Waiter>,
}

struct Waiter {
    go: oneshot::Sender<Go>,
    place: Arc<Place>,
}

/// A launch let through the gate: its slot, asked for in order, and whether it tries alone.
pub(super) struct Go {
    pub(super) slot: Slot,
    pub(super) probe: Option<Probe>,
}

/// The one launch trying while its gate is closed. Dropped without a report, as when it is
/// withdrawn or its wait ends, it lets the next launch try at once.
pub(super) struct Probe {
    gate: Arc<Gate>,
    episode: u64,
    reported: bool,
}

impl Drop for Probe {
    fn drop(&mut self) {
        if !self.reported {
            self.gate.lost(self.episode);
        }
    }
}

impl Gate {
    pub(super) fn cause(&self) -> Option<Cause> {
        let state = self.state.lock().ok()?;
        state.closed.as_ref().map(|closed| closed.cause)
    }

    /// Puts the launch at `place`, which entered the line at `since_ms`, in line at the gate
    /// while it is closed, and answers when it goes on; `None` while the gate is open.
    pub(super) fn wait(&self, since_ms: i64, place: &Arc<Place>) -> Option<oneshot::Receiver<Go>> {
        let mut state = self.state.lock().ok()?;
        state.arrivals += 1;
        let arrival = state.arrivals;
        let closed = state.closed.as_mut()?;
        let (go, gone) = oneshot::channel();
        place.waits_on(Some(closed.cause));
        closed.waiting.insert(
            (since_ms, arrival),
            Waiter {
                go,
                place: place.clone(),
            },
        );
        Some(gone)
    }

    /// A launch of this host failed for a passing reason, `error`, at a step that waits on
    /// `cause`: the gate closes, or, after its probe failed, waits twice as long.
    pub(super) fn failed(self: &Arc<Self>, probe: Option<Probe>, cause: Cause, error: &AppError) {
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
                closed.pause = (closed.pause * 2).min(LAST_PAUSE);
                closed.probing = false;
                closed.cause = cause;
                for waiter in closed.waiting.values() {
                    waiter.place.waits_on(Some(cause));
                }
                closed.pause
            }
            // A launch that began before the gate closed adds no wait.
            Some(_) => return,
            None => {
                state.episode += 1;
                state.closed = Some(Closed {
                    cause,
                    pause: FIRST_PAUSE,
                    probing: false,
                    waiting: BTreeMap::new(),
                });
                eprintln!(
                    "{} launches wait ({error}); one tries again by itself, and the rest follow once it gets going.",
                    host_name(self.host)
                );
                FIRST_PAUSE
            }
        };
        let (gate, episode) = (self.clone(), state.episode);
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            gate.release_probe(episode);
        });
    }

    /// A launch of this host got past where a failure would hold it: the gate opens, and
    /// every launch waiting there goes on in order.
    pub(super) fn passed(&self, probe: Option<Probe>) {
        if let Some(mut probe) = probe {
            probe.reported = true;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed.is_some() {
            eprintln!("{} launches go on.", host_name(self.host));
            self.open(&mut state);
        }
    }

    fn open(&self, state: &mut State) {
        state.episode += 1;
        let Some(closed) = state.closed.take() else {
            return;
        };
        for waiter in closed.waiting.into_values() {
            waiter.place.waits_on(None);
            let slot = Slot::ask(&self.slots);
            // One that stopped waiting meanwhile gives its turn back by dropping it.
            let _ = waiter.go.send(Go { slot, probe: None });
        }
    }

    /// The wait of `episode` ended: the oldest launch still waiting tries alone, or the gate
    /// opens when none waits.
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
            let Some((_, waiter)) = closed.waiting.pop_first() else {
                self.open(&mut state);
                return;
            };
            let go = Go {
                slot: Slot::ask(&self.slots),
                probe: Some(Probe {
                    gate: self.clone(),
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

fn host_name(host: HostProvider) -> &'static str {
    match host {
        HostProvider::Codex => "Codex",
        HostProvider::Claude => "Claude Code",
    }
}
