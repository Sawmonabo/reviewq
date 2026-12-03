//! The change stream of one session's transcript: one shared watcher per session, which polls
//! the agent's file or live transcript and follows its change signals, and the events each
//! reader is sent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use reviewq_protocol::ids::{InputId, RunId, SessionKey, TurnId};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, broadcast, watch};
use tokio::task::JoinHandle;

use super::Transcripts;
use super::file::FileTranscripts;
use super::session::TranscriptSession;
use super::source::SourceAnchor;
use crate::actor::Actor;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::AgentProvider;
use crate::sessions::identity::HostProvider;
use crate::{Core, Error};

type SourceKey = (RunId, SessionKey);

/// Read-only live evidence for a selected transcript. Durable pages remain authoritative.
#[derive(Clone)]
pub enum LiveSignal {
    AssistantDelta {
        turn: TurnId,
        entry: InputId,
        offset: u64,
        text: String,
    },
    Completed,
    Reset,
}

#[derive(Clone, Eq, PartialEq)]
pub struct LiveStamp {
    pub generation: String,
    pub tail: Option<String>,
}

/// Whether the transcript can be read now, as a stream event says it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamAvailability {
    Available,
    Missing,
    Denied,
    Unsupported,
    Disconnected,
}

impl StreamAvailability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Missing => "missing",
            Self::Denied => "denied",
            Self::Unsupported => "unsupported",
            Self::Disconnected => "disconnected",
        }
    }
}

/// The name of a stream event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamEventKind {
    Reset,
    Availability,
    Changed,
    Delta,
}

impl StreamEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Availability => "availability",
            Self::Changed => "changed",
            Self::Delta => "delta",
        }
    }
}

/// One event of the change stream.
pub enum StreamEvent {
    /// The transcript changed, was reset, or became available or unavailable.
    Notice {
        kind: StreamEventKind,
        generation: Option<String>,
        availability: StreamAvailability,
    },
    /// Text the agent is writing now, before its transcript holds it.
    Delta {
        generation: String,
        fragment: Arc<Fragment>,
    },
}

/// The shared watchers of the sessions being read, and the claims of prompt overview builds.
#[derive(Default)]
pub struct Watchers {
    sources: Mutex<HashMap<SourceKey, Weak<SharedWatch>>>,
    index_builds: Mutex<HashMap<SourceKey, Weak<AsyncMutex<()>>>>,
}

impl Watchers {
    /// Holds the one overview build of a session; a second waits for the first.
    pub(super) async fn claim_overview(
        &self,
        session: &TranscriptSession,
    ) -> Result<OwnedMutexGuard<()>, Error> {
        let key = (
            session.target.run_id().clone(),
            session.target.session_key().clone(),
        );
        let guard = {
            let mut builds = self.index_builds.lock().map_err(|_| Error::Internal)?;
            builds.retain(|_, build| build.strong_count() > 0);
            if let Some(active) = builds.get(&key).and_then(Weak::upgrade) {
                active
            } else {
                let active = Arc::new(AsyncMutex::new(()));
                builds.insert(key, Arc::downgrade(&active));
                active
            }
        };
        Ok(guard.lock_owned().await)
    }

    fn open(
        &self,
        source: TranscriptSession,
        reader: Arc<FileTranscripts>,
        live: Option<Arc<dyn AgentProvider>>,
    ) -> Result<Arc<SharedWatch>, Error> {
        let key = (
            source.target.run_id().clone(),
            source.target.session_key().clone(),
        );
        let mut active = self.sources.lock().map_err(|_| Error::Internal)?;
        active.retain(|_, watch| watch.strong_count() != 0);
        if let Some(watch) = active.get(&key).and_then(Weak::upgrade)
            && watch.source == source
        {
            return Ok(watch);
        }
        let (notices, updates) = watch::channel(None);
        let fragments = broadcast::channel(4).0;
        let observer = tokio::spawn(run(
            reader,
            live,
            source.clone(),
            notices,
            fragments.clone(),
        ));
        let result = Arc::new(SharedWatch {
            source,
            updates,
            observer,
            fragments,
        });
        active.insert(key, Arc::downgrade(&result));
        Ok(result)
    }
}

struct SharedWatch {
    source: TranscriptSession,
    updates: watch::Receiver<Option<Update>>,
    observer: JoinHandle<()>,
    fragments: broadcast::Sender<Arc<Fragment>>,
}

impl Drop for SharedWatch {
    fn drop(&mut self) {
        self.observer.abort();
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Update {
    sequence: u64,
    kind: StreamEventKind,
    generation: Option<String>,
    availability: StreamAvailability,
    epoch: u64,
}

/// A piece of text the agent is writing now.
pub struct Fragment {
    epoch: u64,
    pub turn: TurnId,
    pub entry: InputId,
    pub offset: u64,
    pub text: String,
}

/// One reader's events of a session's change stream. The reader's access is checked again
/// before every event.
pub struct Feed {
    core: Core,
    resolve_actor: Box<dyn Fn() -> Option<Actor> + Send + Sync>,
    updates: watch::Receiver<Option<Update>>,
    fragments: broadcast::Receiver<Arc<Fragment>>,
    pending_fragment: Option<Arc<Fragment>>,
    missed_fragments: bool,
    shutdown: watch::Receiver<bool>,
    lease: Arc<SharedWatch>,
    sequence: u64,
    finished: bool,
}

impl Feed {
    /// The session the stream follows.
    pub fn target(&self) -> &SessionTarget {
        &self.lease.source.target
    }

    /// The next event, or `None` when the stream ends: at shutdown, when the reader's access
    /// fails, or after the session stopped matching the one the stream opened.
    pub async fn next(&mut self) -> Option<StreamEvent> {
        loop {
            if self.finished || *self.shutdown.borrow() {
                return None;
            }
            let actor = (self.resolve_actor)()?;
            let target = &self.lease.source.target;
            let scoped = self
                .core
                .transcripts()
                .session(actor, target.run_id().clone(), target.session_key().clone())
                .await
                .ok()?;
            if scoped.value != self.lease.source {
                self.finished = true;
                return Some(StreamEvent::Notice {
                    kind: StreamEventKind::Reset,
                    generation: None,
                    availability: StreamAvailability::Disconnected,
                });
            }
            let message = self.updates.borrow_and_update().clone();
            if let Some(message) = message {
                if self.missed_fragments || message.sequence > self.sequence {
                    let kind = if std::mem::take(&mut self.missed_fragments)
                        || (self.sequence != 0
                            && message.sequence > self.sequence.saturating_add(1))
                    {
                        StreamEventKind::Reset
                    } else {
                        message.kind
                    };
                    self.sequence = message.sequence;
                    return Some(StreamEvent::Notice {
                        kind,
                        generation: message.generation,
                        availability: message.availability,
                    });
                }
                if let Some(fragment) = self.pending_fragment.take()
                    && message.availability == StreamAvailability::Available
                    && fragment.epoch == message.epoch
                    && let Some(generation) = message.generation
                {
                    return Some(StreamEvent::Delta {
                        generation,
                        fragment,
                    });
                }
            }
            tokio::select! {
                result = self.updates.changed() => if result.is_err() { return None; },
                _ = self.shutdown.changed() => return None,
                result = self.fragments.recv() => match result {
                    Ok(fragment) => self.pending_fragment = Some(fragment),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        self.missed_fragments = true;
                        self.fragments = self.fragments.resubscribe();
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
                _ = tokio::time::sleep(Duration::from_secs(15)) => {},
            }
        }
    }
}

impl Transcripts<'_> {
    /// Opens a reader's change stream of a session already loaded for it, sharing the
    /// session's one watcher. `resolve_actor` reads the reader again before every event.
    pub fn stream(
        &self,
        source: TranscriptSession,
        resolve_actor: Box<dyn Fn() -> Option<Actor> + Send + Sync>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Feed, Error> {
        let lease = self.core.0.transcripts.watchers.open(
            source,
            self.files().clone(),
            self.live_agent()?.cloned(),
        )?;
        Ok(Feed {
            core: self.core.clone(),
            resolve_actor,
            updates: lease.updates.clone(),
            fragments: lease.fragments.subscribe(),
            pending_fragment: None,
            missed_fragments: false,
            shutdown,
            sequence: 0,
            finished: false,
            lease,
        })
    }
}

async fn run(
    reader: Arc<FileTranscripts>,
    live_agent: Option<Arc<dyn AgentProvider>>,
    session: TranscriptSession,
    publish: watch::Sender<Option<Update>>,
    fragments: broadcast::Sender<Arc<Fragment>>,
) {
    let host = live_agent
        .as_deref()
        .and_then(AgentProvider::live_transcript);
    let mut previous: Option<SourceAnchor> = None;
    let mut last_live: Option<LiveStamp> = None;
    let mut last_availability = None;
    let mut sequence = 0_u64;
    let mut epoch = 0_u64;
    let mut reset_live = false;
    let mut live = None;
    let mut retry_live = tokio::time::Instant::now();
    let mut delay = Duration::from_secs(1);
    let mut events = None;
    loop {
        let check = reader.poll_head(session.clone(), previous.clone()).await;
        let mut stamped = None;
        let mut file_path = None;
        let (current, availability, reset) = match check {
            Ok(Some(stamp)) => {
                file_path = Some(stamp.path);
                (
                    Some(stamp.anchor),
                    StreamAvailability::Available,
                    stamp.reset || last_live.is_some(),
                )
            }
            Ok(None)
                if session.binding.identity().provider() == HostProvider::Codex
                    && host.is_some() =>
            {
                match host
                    .as_ref()
                    .expect("matched host")
                    .stamp(session.clone())
                    .await
                {
                    Ok(stamp) => {
                        let reset = last_live
                            .as_ref()
                            .is_some_and(|last| last.generation != stamp.generation)
                            || previous.is_some();
                        stamped = Some(stamp);
                        (None, StreamAvailability::Available, reset)
                    }
                    Err(Error::NotFound) => (None, StreamAvailability::Missing, false),
                    Err(Error::Forbidden | Error::Unauthorized) => {
                        (None, StreamAvailability::Denied, false)
                    }
                    Err(Error::Busy) => {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                    Err(_) => (None, StreamAvailability::Disconnected, false),
                }
            }
            Err(Error::Busy) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            Ok(None) | Err(Error::NotFound) => (None, StreamAvailability::Missing, false),
            Err(Error::Forbidden | Error::Unauthorized) => {
                (None, StreamAvailability::Denied, false)
            }
            Err(Error::InvalidRequest) => (None, StreamAvailability::Unsupported, false),
            Err(_) => (None, StreamAvailability::Disconnected, false),
        };
        let source_reset = reset;
        let reset = reset || std::mem::take(&mut reset_live);
        let selected_generation = current
            .as_ref()
            .map(|anchor| anchor.generation.clone())
            .or_else(|| stamped.as_ref().map(|stamp| stamp.generation.clone()));
        let selected_file = file_path.zip(current.clone());
        let changed = current
            .as_ref()
            .is_some_and(|value| previous.as_ref() != Some(value))
            || stamped
                .as_ref()
                .is_some_and(|value| last_live.as_ref() != Some(value));
        let changed_availability = last_availability != Some(availability);
        if source_reset || changed_availability {
            live = None;
            events = None;
            retry_live = tokio::time::Instant::now();
        }
        if changed || changed_availability || reset {
            sequence = sequence.saturating_add(1);
            if reset || changed_availability {
                epoch = sequence;
            }
            let kind = if reset {
                StreamEventKind::Reset
            } else if changed_availability {
                StreamEventKind::Availability
            } else {
                StreamEventKind::Changed
            };
            let generation = selected_generation
                .clone()
                .or_else(|| previous.as_ref().map(|anchor| anchor.generation.clone()))
                .or_else(|| last_live.as_ref().map(|stamp| stamp.generation.clone()));
            if publish
                .send(Some(Update {
                    sequence,
                    kind,
                    generation,
                    availability,
                    epoch,
                }))
                .is_err()
            {
                return;
            }
        }
        let file_available = current.is_some();
        if file_available {
            previous = current;
            last_live = None;
        } else if stamped.is_some() {
            previous = None;
            last_live = stamped;
            events = None;
        }
        last_availability = Some(availability);
        delay = if availability == StreamAvailability::Available {
            Duration::from_secs(1)
        } else {
            (delay * 2).min(Duration::from_secs(30))
        };
        if file_available && events.is_none() {
            events = reader.watch(session.clone()).await.ok().flatten();
        }
        if availability == StreamAvailability::Available
            && live.is_none()
            && let Some(host) = host.as_ref()
            && session.binding.identity().provider() == HostProvider::Codex
            && tokio::time::Instant::now() >= retry_live
            && let Some(generation) = selected_generation
        {
            // Keep the host connection read-only. Starting or resuming a thread is an effect.
            live = host
                .signals(session.clone(), selected_file, generation)
                .await
                .ok()
                .flatten();
            retry_live = tokio::time::Instant::now() + Duration::from_secs(10);
        }
        let poll = tokio::time::sleep(delay);
        tokio::pin!(poll);
        loop {
            tokio::select! {
                result = async {
                    match events.as_mut() {
                        Some(watch) => watch.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if result != Ok(true) { events = None; }
                    tokio::time::sleep(Duration::from_millis(75)).await;
                    break;
                }
                signal = async {
                    match live.as_mut() {
                        Some(watch) => watch.recv().await,
                        None => std::future::pending().await,
                    }
                } => match signal {
                    Ok(LiveSignal::AssistantDelta { turn, entry, offset, text })
                        if availability == StreamAvailability::Available => {
                            let _ = fragments.send(Arc::new(Fragment { epoch, turn, entry, offset, text }));
                    }
                    Ok(LiveSignal::AssistantDelta { .. }) => {}
                    Ok(LiveSignal::Completed) => break,
                    Ok(LiveSignal::Reset) => {
                        reset_live = true;
                        break;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        live = live.as_ref().map(broadcast::Receiver::resubscribe);
                        reset_live = true;
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        live = None;
                        reset_live = true;
                        break;
                    }
                },
                () = &mut poll => break,
            }
        }
    }
}
