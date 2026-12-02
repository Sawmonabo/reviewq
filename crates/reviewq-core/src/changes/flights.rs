//! One read of a diff page shared by the callers asking for it at once: the first opens it,
//! and up to four read the same bytes as they arrive, each decoding on its own thread.

use std::collections::VecDeque;
use std::io::{self, Cursor, Read};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::{Notify, mpsc, watch};

use super::State;
use super::body::{self, DiffPage, Selection};
use super::revision::first_ordinal;
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::DiffPageResponse;
use crate::providers::http::{Response, ResponseReader};

const MAX_FLIGHTS: usize = 4;
const MAX_SUBSCRIBERS: usize = 4;
const CHUNK_BYTES: usize = 32 * 1024;
const REPLAY_CHUNKS: usize = 4;

#[derive(Clone, Default)]
pub(super) struct Flights(Arc<Mutex<Vec<FlightEntry>>>);

impl Flights {
    fn join(&self, key: PageKey) -> Result<Option<Joined>, Error> {
        let mut flights = self.0.lock().map_err(|_| Error::Internal)?;
        flights.retain(|entry| entry.flight.strong_count() != 0);
        if let Some(flight) = flights
            .iter()
            .find(|entry| entry.key == key)
            .and_then(|entry| entry.flight.upgrade())
        {
            return Ok(flight.listen()?.map(|listener| Joined {
                listener,
                new_flight: None,
            }));
        }
        if flights.len() == MAX_FLIGHTS {
            return Ok(None);
        }
        let flight = Arc::new(Flight {
            state: Mutex::new(FlightState {
                next_id: 1,
                readers: Vec::new(),
                replay: Some(VecDeque::new()),
            }),
            idle: Notify::new(),
            ended: watch::channel(None).0,
        });
        let listener = flight.listen()?.ok_or(Error::Internal)?;
        flights.push(FlightEntry {
            key,
            flight: Arc::downgrade(&flight),
        });
        Ok(Some(Joined {
            listener,
            new_flight: Some(flight),
        }))
    }
}

struct FlightEntry {
    key: PageKey,
    flight: Weak<Flight>,
}

#[derive(PartialEq, Eq)]
struct PageKey {
    source: MrIdentity,
    revision: String,
    page: u32,
    limit: u16,
}

type Chunk = Arc<[u8]>;
type End = Result<(Result<(), Error>, Option<u32>), Error>;

struct Flight {
    state: Mutex<FlightState>,
    idle: Notify,
    ended: watch::Sender<Option<End>>,
}

impl Flight {
    fn listen(self: &Arc<Self>) -> Result<Option<Listener>, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Internal)?;
        let Some(replay) = state.replay.clone() else {
            return Ok(None);
        };
        if state.readers.len() == MAX_SUBSCRIBERS {
            return Ok(None);
        }
        let id = state.next_id;
        state.next_id += 1;
        let (sender, incoming) = mpsc::channel(1);
        state.readers.push((id, sender));
        Ok(Some(Listener {
            _interest: Interest {
                flight: self.clone(),
                id,
            },
            input: Input {
                current: Cursor::new(Arc::default()),
                replay,
                incoming,
            },
            ended: self.ended.subscribe(),
        }))
    }

    async fn run(self: Arc<Self>, open: impl Future<Output = Result<DiffPageResponse, Error>>) {
        let end = tokio::select! {
            biased;
            _ = self.idle.notified() => Err(Error::Unavailable),
            end = async {
                let DiffPageResponse { response, next } = open.await?;
                Ok((self.pump(response).await, next))
            } => end,
        };
        // Publish the classified transport outcome before the decoders see EOF.
        self.ended.send_replace(Some(end));
        if let Ok(mut state) = self.state.lock() {
            state.replay = None;
            state.readers.clear();
        }
    }

    async fn pump(&self, mut response: Response) -> Result<(), Error> {
        response.check_body_length()?;
        while let Some(chunk) = response.chunk().await? {
            for bytes in chunk.chunks(CHUNK_BYTES) {
                let chunk = Arc::<[u8]>::from(bytes);
                for sender in self.publish(&chunk)? {
                    let _ = sender.send(chunk.clone()).await;
                }
            }
        }
        Ok(())
    }

    fn publish(&self, chunk: &Chunk) -> Result<Vec<mpsc::Sender<Chunk>>, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Internal)?;
        if let Some(replay) = &mut state.replay {
            if replay.len() < REPLAY_CHUNKS {
                replay.push_back(chunk.clone());
            } else {
                state.replay = None;
            }
        }
        Ok(state
            .readers
            .iter()
            .map(|(_, sender)| sender.clone())
            .collect())
    }
}

struct FlightState {
    next_id: u64,
    readers: Vec<(u64, mpsc::Sender<Chunk>)>,
    replay: Option<VecDeque<Chunk>>,
}

struct Listener {
    _interest: Interest,
    input: Input,
    ended: watch::Receiver<Option<End>>,
}

impl Listener {
    async fn decode<T: Send + 'static>(
        self,
        decode: impl FnOnce(ResponseReader) -> Result<T, Error> + Send + 'static,
    ) -> Result<(Result<T, Error>, Option<u32>), Error> {
        let Self {
            _interest,
            input,
            mut ended,
        } = self;
        let value = tokio::task::spawn_blocking(move || decode(Box::new(input)))
            .await
            .map_err(|_| Error::Unavailable)?;
        if let Some(end) = ended.borrow().clone() {
            return with_end(value, end);
        }
        // A local parser failure can detach without interrupting the other readers.
        if let Err(error) = value {
            return Err(error);
        }
        ended.changed().await.map_err(|_| Error::Unavailable)?;
        let end = ended.borrow().clone().ok_or(Error::Internal)?;
        with_end(value, end)
    }
}

struct Joined {
    listener: Listener,
    new_flight: Option<Arc<Flight>>,
}

struct Interest {
    flight: Arc<Flight>,
    id: u64,
}

impl Drop for Interest {
    fn drop(&mut self) {
        if let Ok(mut state) = self.flight.state.lock() {
            state.readers.retain(|(id, _)| *id != self.id);
            if state.readers.is_empty() {
                state.replay = None;
                self.flight.idle.notify_one();
            }
        }
    }
}

struct Input {
    current: Cursor<Chunk>,
    replay: VecDeque<Chunk>,
    incoming: mpsc::Receiver<Chunk>,
}

impl Read for Input {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.current.read(bytes)?;
        if read != 0 || bytes.is_empty() {
            return Ok(read);
        }
        let Some(next) = self
            .replay
            .pop_front()
            .or_else(|| self.incoming.blocking_recv())
        else {
            return Ok(0);
        };
        self.current = Cursor::new(next);
        self.current.read(bytes)
    }
}

impl State {
    /// One page of files decoded as `selection` asks, read once with any caller reading it at
    /// the same time, and the page after it.
    pub(super) async fn scan_diffs(
        &self,
        page: u32,
        limit: u16,
        selection: &Selection,
    ) -> Result<(DiffPage, Option<u32>), Error> {
        let first = first_ordinal(page, limit)?;
        let data_dir = self.leases.data_dir.clone();
        let source = &selection.source;
        let revision = &selection.revision;
        let selection = selection.clone();
        let reads = self.reads.clone();
        let (scanned, next) = self
            .read_page(source, revision, page, limit, move |body| {
                body::read_page(reads.diff_reader(body), &data_dir, first, limit, &selection)
            })
            .await?;
        let scanned = scanned?;
        if next.is_some() && scanned.files.len() != usize::from(limit) {
            return Err(Error::Unavailable);
        }
        Ok((scanned, next))
    }

    /// Decodes one diff page with `decode`, joining a read of the same page in flight when its
    /// first bytes are still kept, and the page after it.
    pub(super) async fn read_page<T: Send + 'static>(
        &self,
        source: &MrIdentity,
        revision: &str,
        page: u32,
        limit: u16,
        decode: impl FnOnce(ResponseReader) -> Result<T, Error> + Send + 'static,
    ) -> Result<(Result<T, Error>, Option<u32>), Error> {
        let key = PageKey {
            source: source.clone(),
            revision: revision.to_owned(),
            page,
            limit,
        };
        if let Some(joined) = self.leases.flights.join(key)? {
            if let Some(flight) = joined.new_flight {
                let reads = self.reads.clone();
                let source = source.clone();
                tokio::spawn(async move {
                    flight.run(reads.diff_page(source, page, limit)).await;
                });
            }
            return joined.listener.decode(decode).await;
        }
        // A late subscriber outside the replay prefix makes a fresh bounded read.
        let DiffPageResponse { response, next } =
            self.reads.diff_page(source.clone(), page, limit).await?;
        Ok((response.decode(decode).await, next))
    }
}

fn with_end<T>(
    value: Result<T, Error>,
    end: End,
) -> Result<(Result<T, Error>, Option<u32>), Error> {
    let (transport, next) = end?;
    Ok((transport.and(value), next))
}
