use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reviewq_protocol::ids::{InputId, SessionKey};
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::idle_cache::{Boundary, IdleCache};
use reviewq_utils::wait;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, oneshot};

use super::positions::HeldCall;
use super::read::Prepared;
use super::records::{self, ReadMode, RecordScope};
use super::{Cancel, FileSource, position, read, reader};
use crate::Error;
use crate::transcripts::content::{Content, FileContentRef};

const MAX_STREAMS: usize = 4;
const BLOCK: usize = 16 * 1024;
const RETAIN_FOR: Duration = Duration::from_secs(20);

type Key = (SessionKey, FileContentRef);
type Slot = Arc<AsyncMutex<Option<Read>>>;

/// A full-output read: its text, or the call of the held result it names, for step 2.
pub enum Streamed {
    Content(Content),
    Held(HeldCall),
}

pub struct Streams {
    /// A stream is kept while it was used within `RETAIN_FOR` or while a reader holds it.
    active: Mutex<IdleCache<Key, Slot>>,
    /// One per stream being read. A reader holds one while it reads, so a reader that holds
    /// one always finds a free place or a stream no one else is reading.
    readers: Arc<Semaphore>,
}

impl Streams {
    pub async fn read(
        &self,
        session: SessionKey,
        reference: FileContentRef,
        source: FileSource,
        (offset, limit): (u64, usize),
        restored: Option<InputId>,
    ) -> Result<Streamed, Error> {
        let _reader =
            wait::owned_until(self.readers.clone(), tokio::time::Instant::now() + LONG).await?;
        let key = (session, reference.clone());
        let slot = self.slot(key)?;
        let mut current = slot.lock().await;
        let can_continue = current.as_ref().is_some_and(|read| {
            read.at == offset
                || read
                    .previous
                    .as_ref()
                    .is_some_and(|prev| prev.0 == offset && prev.1 == limit)
        });
        if !can_continue {
            current.take();
            match Read::start(source, reference, offset, restored).await? {
                Started::Read(read) => *current = Some(read),
                Started::Held(held) => return Ok(Streamed::Held(held)),
            }
        }
        let read = current.as_mut().ok_or(Error::Internal)?;
        let result = read.next(offset, limit).await;
        if result.is_err() {
            current.take();
        }
        result.map(Streamed::Content)
    }

    fn slot(&self, key: Key) -> Result<Slot, Error> {
        let in_use = |slot: &Slot| Arc::strong_count(slot) > 1;
        let mut active = self.active.lock().map_err(|_| Error::Internal)?;
        active.expire(Instant::now(), in_use);
        if let Some(slot) = active.get(&key).cloned() {
            active.touch(&key, Instant::now());
            return Ok(slot);
        }
        let slot = active
            .insert(key, Arc::new(AsyncMutex::new(None)), Instant::now(), in_use)
            .map_err(|_| Error::Internal)?;
        Ok(slot.clone())
    }
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            active: Mutex::new(IdleCache::new(MAX_STREAMS, RETAIN_FOR, Boundary::KeepBelow)),
            readers: Arc::new(Semaphore::new(MAX_STREAMS)),
        }
    }
}

/// A stream begun, or the held result its part is.
enum Started {
    Read(Read),
    Held(HeldCall),
}

struct Read {
    generation: String,
    at: u64,
    length: u64,
    buffer: Vec<u8>,
    output: mpsc::Receiver<Result<Vec<u8>, Error>>,
    previous: Option<(u64, usize, Content)>,
    /// Stops the blocking read when the stream goes.
    _cancel: Cancel,
}

impl Read {
    async fn start(
        source: FileSource,
        reference: FileContentRef,
        offset: u64,
        restored: Option<InputId>,
    ) -> Result<Started, Error> {
        let generation = reference.generation.clone();
        let (metadata, ready) = oneshot::channel();
        let (publish, output) = mpsc::channel(2);
        let stop = Cancel::new();
        let cancel = stop.flag();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let prepared =
                match read::content_source(&source, &reference, restored.as_ref(), &cancel) {
                    Ok(Prepared::Source(prepared)) if offset <= prepared.bytes => prepared,
                    Ok(Prepared::Source(_)) => {
                        let _ = metadata.send(Err(Error::InvalidRequest));
                        return;
                    }
                    Ok(Prepared::Held(held)) => {
                        let _ = metadata.send(Ok(Err(held)));
                        return;
                    }
                    Err(error) => {
                        let _ = metadata.send(Err(error));
                        return;
                    }
                };
            if metadata.send(Ok(Ok(prepared.bytes))).is_err() {
                return;
            }
            let mut write = Writer {
                send: publish,
                runtime,
                buffer: Vec::with_capacity(BLOCK),
                skip: offset,
                seen: 0,
                maximum: prepared.bytes,
            };
            let input = reader::input(
                &source.file,
                reference.position.offset,
                prepared.end,
                &cancel,
            );
            let observed = records::read_record(
                source.format,
                input,
                RecordScope {
                    session: &source.session_id,
                    root: source.root_session.as_ref(),
                },
                ReadMode::Stream {
                    field: prepared.field,
                    out: &mut write,
                },
            );
            if observed
                .is_ok_and(|record| record.is_some_and(|record| record.id == reference.entry))
                && write.seen == prepared.bytes
                && read::verify_content(&source, &reference).is_ok()
            {
                let _ = write.flush();
            } else {
                let _ = write.send(Err(Error::CursorExpired));
            }
        });
        let length = match ready.await.map_err(|_| Error::Unavailable)?? {
            Ok(length) => length,
            Err(held) => return Ok(Started::Held(held)),
        };
        Ok(Started::Read(Self {
            generation,
            at: offset,
            length,
            buffer: Vec::new(),
            output,
            previous: None,
            _cancel: stop,
        }))
    }

    async fn next(&mut self, offset: u64, limit: usize) -> Result<Content, Error> {
        if let Some((from, prior_limit, response)) = &self.previous
            && (*from, *prior_limit) == (offset, limit)
        {
            return Ok(response.clone());
        }
        let requested = (self.length - self.at).min(limit as u64) as usize;
        self.fill(requested).await?;
        let prefix = position::readable_prefix(&self.buffer[..requested])?;
        if requested > 0 && prefix.is_empty() {
            return Err(Error::CursorExpired);
        }
        let count = prefix.len();
        let text = prefix.to_owned();
        self.buffer.drain(..count);
        self.at += count as u64;
        let reply = Content {
            generation: self.generation.clone(),
            text,
            next_offset: (self.at < self.length).then_some(self.at),
        };
        self.previous = Some((offset, limit, reply.clone()));
        Ok(reply)
    }

    async fn fill(&mut self, requested: usize) -> Result<(), Error> {
        while self.buffer.len() < requested {
            let part = self.output.recv().await.ok_or(Error::Unavailable)??;
            self.buffer.extend(part);
        }
        Ok(())
    }
}

struct Writer {
    send: mpsc::Sender<Result<Vec<u8>, Error>>,
    runtime: tokio::runtime::Handle,
    buffer: Vec<u8>,
    skip: u64,
    seen: u64,
    maximum: u64,
}

impl Writer {
    fn send(&self, bytes: Result<Vec<u8>, Error>) -> io::Result<()> {
        self.runtime
            .block_on(async { tokio::time::timeout(RETAIN_FOR, self.send.send(bytes)).await })
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "history reader timed out"))?
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "history reader closed"))
    }
}

impl Write for Writer {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let size = bytes.len();
        self.seen = self
            .seen
            .checked_add(size as u64)
            .filter(|total| *total <= self.maximum)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Body length changed."))?;
        let skip = self.skip.min(size as u64) as usize;
        self.skip -= skip as u64;
        bytes = &bytes[skip..];
        while !bytes.is_empty() {
            if self.buffer.len() == BLOCK {
                self.flush()?;
            }
            let length = bytes.len().min(BLOCK - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..length]);
            bytes = &bytes[length..];
        }
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let bytes = std::mem::replace(&mut self.buffer, Vec::with_capacity(BLOCK));
            self.send(Ok(bytes))?;
        }
        Ok(())
    }
}
