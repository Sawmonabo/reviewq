use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reviewq_protocol::ids::InputId;
use reviewq_store::{IndexProof, IndexReader, IndexWriter, SearchIndex};
use sha2::{Digest, Sha256};

use super::document;
use super::scan::{Body, DECODE_BLOCK, bodies, project_body, verify_observation};
use super::{SearchQuery, SourceObservation};
use crate::markdown::displayed_markdown;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::transcript::ToolProof;
use crate::search::FoldedText;
use crate::transcripts::content::FileContentRef;
use crate::transcripts::document::MAX_INDEX_BYTES;
use crate::transcripts::file::documents::Documents;
use crate::transcripts::file::reader::{self, Lines};
use crate::transcripts::file::records::{self, ReadMode, RecordScope, StringSpan};
use crate::transcripts::file::{Cancel, FileSource, json_string, position};
use crate::transcripts::tools::stream_value;
use crate::{Error, WeakCore};

const MIN_SOURCE_BYTES: u64 = 1024 * 1024;
const MAX_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RECORD_WORK: u64 = 12 * 1024 * 1024;
const BUILD_TIME: Duration = Duration::from_secs(15);
const REBUILD_QUIET: Duration = Duration::from_secs(2);
const REBUILD_COOLDOWN: Duration = Duration::from_secs(8);
const CARRY: usize = 256;

pub struct Acceleration {
    /// Core holds the file reads that hold this, so it reaches core without keeping it open.
    core: WeakCore,
    interest: Mutex<Option<Interest>>,
}

impl Acceleration {
    pub(crate) fn new(core: WeakCore) -> Self {
        Self {
            core,
            interest: Mutex::default(),
        }
    }

    pub fn use_index(
        &self,
        source: &FileSource,
        owner: &SessionTarget,
        observation: &SourceObservation,
        query: &SearchQuery,
        documents: &Arc<Documents>,
    ) -> Option<IndexReader> {
        let bytes = observation.high_water;
        let source_key = scope(source, owner)?;
        let key = observation_key(source_key, observation);
        let literal = query.literal.folded();
        let length = literal
            .char_indices()
            .nth(3)
            .map_or(literal.len(), |(byte, _)| byte);
        let trigram = &literal[..length];
        let eligible = trigram.chars().count() == 3 && !trigram.contains('\0');
        let core = self.core.upgrade().ok()?;
        let current = eligible
            .then(|| core.store().search_index().reader(key, trigram))
            .flatten();
        let mut interest = self.interest.lock().ok()?;
        if interest.as_ref().is_none_or(|prior| prior.key != key) {
            let previous = interest.take();
            let attempted = previous
                .as_ref()
                .filter(|old| old.owner == *owner)
                .and_then(|old| old.attempted);
            if let Some(stop) = previous.and_then(|old| old.build) {
                stop.store(true, Ordering::Relaxed);
            }
            *interest = Some(Interest {
                key,
                owner: owner.clone(),
                seen: Instant::now(),
                attempted,
                build: None,
            });
            return current;
        }
        if query.from.is_none() && bytes >= MIN_SOURCE_BYTES && current.is_none() && eligible {
            let interest = interest.as_mut()?;
            if interest.attempted.is_some_and(|last| {
                last.elapsed() < REBUILD_COOLDOWN || interest.seen.elapsed() < REBUILD_QUIET
            }) {
                return current;
            }
            if interest
                .build
                .as_ref()
                .is_some_and(|job| job.load(Ordering::Relaxed))
            {
                interest.build.take();
            }
            if interest.build.is_none() {
                let copied = FileSource {
                    file: source.file.try_clone().ok()?,
                    format: source.format,
                    session_id: source.session_id.clone(),
                    fingerprint: source.fingerprint,
                    root_session: source.root_session.clone(),
                    path: source.path.clone(),
                };
                let observation = observation.clone();
                let owner = owner.clone();
                let documents = documents.clone();
                let stop = Arc::new(AtomicBool::new(false));
                interest.attempted = Some(Instant::now());
                interest.build = Some(stop.clone());
                tokio::task::spawn_blocking(move || {
                    if let Ok(generation) = position::generation(&copied) {
                        let source = IndexedSource {
                            source: &copied,
                            owner: &owner,
                            observation: &observation,
                            generation: &generation,
                            documents: &documents,
                        };
                        let _ = build(source, source_key, key, core.store().search_index(), &stop);
                    }
                    stop.store(true, Ordering::Relaxed);
                });
            }
        }
        current
    }
}

impl Drop for Acceleration {
    fn drop(&mut self) {
        if let Ok(interest) = self.interest.get_mut()
            && let Some(stop) = interest.as_ref().and_then(|item| item.build.as_ref())
        {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

struct Interest {
    key: [u8; 32],
    owner: SessionTarget,
    seen: Instant,
    attempted: Option<Instant>,
    build: Option<Arc<AtomicBool>>,
}

struct Budget<'a> {
    left: u64,
    deadline: Instant,
    cancel: &'a AtomicBool,
}

impl<'a> Budget<'a> {
    fn check(&self) -> Result<(), Error> {
        Cancel::check(self.cancel)?;
        if Instant::now() >= self.deadline {
            return Err(Error::Busy);
        }
        Ok(())
    }
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.check()?;
        self.left = self.left.checked_sub(bytes).ok_or(Error::Busy)?;
        Ok(())
    }
    fn guard<R: Read>(&self, read: R) -> Guarded<'a, R> {
        Guarded {
            read,
            stop: self.cancel,
            deadline: self.deadline,
        }
    }
}

struct Guarded<'a, R> {
    read: R,
    stop: &'a AtomicBool,
    deadline: Instant,
}

impl<R: Read> Read for Guarded<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) || Instant::now() >= self.deadline {
            return Err(io::Error::other("Transcript index work ended."));
        }
        self.read.read(bytes)
    }
}

struct IndexedSource<'a> {
    source: &'a FileSource,
    owner: &'a SessionTarget,
    observation: &'a SourceObservation,
    generation: &'a str,
    documents: &'a Documents,
}

struct DigestWriter<'a>(&'a mut Sha256);

impl Write for DigestWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Hashing<'a, R> {
    read: R,
    hash: &'a mut Sha256,
}

impl<R: Read> Read for Hashing<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let size = self.read.read(bytes)?;
        self.hash.update(&bytes[..size]);
        Ok(size)
    }
}

struct BodyProjection<'a> {
    source: &'a FileSource,
    record: &'a InputId,
    span: Range<u64>,
    body: Body,
    string_span: Option<StringSpan>,
}

impl BodyProjection<'_> {
    fn cover(self, index: &mut IndexWriter, work: &Budget<'_>) -> Result<bool, Error> {
        let mark = self.body.markdown;
        let mut sink = Chunks {
            index,
            bytes: Vec::new(),
            mark,
            error: None,
            total: 0,
            eligible: true,
        };
        let projected = match self.string_span {
            Some(field) if field.string => {
                json_string::visit(&self.source.file, field.span, |text| {
                    work.check()?;
                    sink.write_all(text.as_bytes())
                        .map_err(|_| Error::Unavailable)
                })
                .is_ok()
            }
            Some(field) => {
                let input = work.guard(reader::input(
                    &self.source.file,
                    field.span.start,
                    field.span.end,
                    work.cancel,
                ));
                stream_value(input, &mut sink).is_ok_and(|bytes| bytes == self.body.bytes)
            }
            None => {
                let input = work.guard(reader::input(
                    &self.source.file,
                    self.span.start,
                    self.span.end,
                    work.cancel,
                ));
                project_body(self.source, self.record, &self.body, input, &mut sink)
            }
        };
        if let Some(error) = sink.error {
            return Err(error);
        }
        work.check()?;
        if !projected || sink.total != self.body.bytes {
            return Ok(false);
        }
        if mark {
            let Some(display) = position::readable_prefix(&sink.bytes)
                .ok()
                .and_then(displayed_markdown)
            else {
                return Ok(false);
            };
            sink.bytes = display.into_bytes();
        }
        sink.flush_chunk(true)?;
        Ok(sink.eligible)
    }
}

struct Chunks<'a> {
    index: &'a mut IndexWriter,
    bytes: Vec<u8>,
    mark: bool,
    error: Option<Error>,
    total: u64,
    eligible: bool,
}

impl Chunks<'_> {
    fn flush_chunk(&mut self, final_chunk: bool) -> Result<(), Error> {
        let text = position::readable_prefix(&self.bytes)?;
        let folded = FoldedText::new(text);
        if folded.as_str().contains('\0') {
            self.eligible = false;
        }
        if !folded.as_str().is_empty() && self.eligible {
            self.index.folded_chunk(folded.as_str())?;
        }
        let cut = if final_chunk {
            text.len()
        } else {
            folded.settled_prefix(CARRY).byte
        };
        if cut == 0 && self.bytes.len() >= 64 * 1024 {
            self.eligible = false;
            self.bytes.clear();
        } else {
            self.bytes.drain(..cut);
        }
        Ok(())
    }
}

impl Write for Chunks<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.total += bytes.len() as u64;
        if self.eligible {
            self.bytes.extend_from_slice(bytes);
            if !self.mark
                && self.bytes.len() >= DECODE_BLOCK
                && let Err(error) = self.flush_chunk(false)
            {
                self.error = Some(error.clone());
                return Err(io::Error::other(error));
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn scope(source: &FileSource, owner: &SessionTarget) -> Option<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(b"reviewq-reading-fts5-trigram-v4\0");
    for field in [owner.run_id().as_str(), owner.session_key().as_str()] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    let stamp = source.file.metadata().ok()?;
    digest.update(source.fingerprint);
    digest.update(stamp.dev().to_be_bytes());
    digest.update(stamp.ino().to_be_bytes());
    Some(digest.finalize().into())
}

fn observation_key(scope: [u8; 32], observation: &SourceObservation) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(scope);
    digest.update(observation.version);
    digest.update(observation.high_water.to_be_bytes());
    digest.finalize().into()
}

fn build(
    indexed: IndexedSource<'_>,
    scope: [u8; 32],
    key: [u8; 32],
    store: &SearchIndex,
    stop: &AtomicBool,
) -> Result<(), Error> {
    let source = indexed.source;
    let observation = indexed.observation;
    // Leave room for visibility proof lookbacks and overlapping escape-safe reads.
    let mut work = Budget {
        left: MAX_INPUT_BYTES - 8 * 1024 * 1024,
        deadline: Instant::now() + BUILD_TIME,
        cancel: stop,
    };
    let mut prefix = Sha256::new();
    let previous = store
        .proof(scope)
        .filter(|old| old.high_water < observation.high_water);
    let reuse = if let Some(previous) = previous {
        work.charge(previous.covered_through)?;
        let mut source_bytes = work.guard(reader::input(
            &source.file,
            0,
            previous.covered_through,
            stop,
        ));
        io::copy(&mut source_bytes, &mut DigestWriter(&mut prefix))
            .map_err(|_| Error::Unavailable)?;
        verify_observation(source, observation)?;
        if <[u8; 32]>::from(prefix.clone().finalize()) == previous.prefix_hash {
            Some(previous)
        } else {
            prefix = Sha256::new();
            None
        }
    } else {
        None
    };
    let mut index = store.writer(key, reuse)?;
    let mut capped = reuse.is_some_and(|previous| previous.capped);
    let mut lines = Lines::new(&source.file, stop);
    let mut proof = source.format.tool_proof(&source.file, stop);
    while !capped
        && index.covered_through() < observation.high_water
        && work.left > 0
        && work.check().is_ok()
    {
        let start = index.covered_through();
        let end = match lines.next(start, observation.high_water, &mut work.left) {
            Ok(end) => end,
            Err(Error::PayloadTooLarge) => break,
            Err(error) => return Err(error),
        };
        let mut with_record = prefix.clone();
        match index_record(
            &indexed,
            &lines,
            proof.as_mut(),
            start..end,
            &mut work,
            &mut index,
            &mut with_record,
        ) {
            Ok(()) => prefix = with_record,
            Err(Error::PayloadTooLarge) => capped = true,
            Err(Error::Busy) => break,
            Err(error) => return Err(error),
        }
    }
    Cancel::check(stop)?;
    verify_observation(source, observation)?;
    let covered_through = index.covered_through();
    index.publish(IndexProof {
        source: scope,
        observation: key,
        high_water: observation.high_water,
        covered_through,
        prefix_hash: prefix.finalize().into(),
        capped,
    })?;
    Ok(())
}

fn index_record(
    indexed: &IndexedSource<'_>,
    lines: &Lines<'_>,
    visibility: &mut dyn ToolProof,
    span: Range<u64>,
    work: &mut Budget<'_>,
    index: &mut IndexWriter,
    prefix: &mut Sha256,
) -> Result<(), Error> {
    let source = indexed.source;
    let bytes = span.end - span.start;
    work.charge(bytes)?;
    let mut input = Hashing {
        read: work.guard(lines.input(span.start, span.end)),
        hash: prefix,
    };
    let record = if bytes <= MAX_RECORD_WORK {
        records::read_record(
            source.format,
            &mut input,
            RecordScope {
                session: &source.session_id,
                root: source.root_session.as_ref(),
            },
            ReadMode::Search,
        )
    } else {
        Err(Error::PayloadTooLarge)
    };
    let remainder = io::copy(&mut input, &mut io::sink());
    work.check()?;
    remainder.map_err(|_| Error::Unavailable)?;
    index.begin_record(span.start)?;
    if record.as_ref().is_ok_and(|record| {
        record
            .as_ref()
            .is_some_and(|record| !source.format.certifies(record))
    }) {
        // An output can be appended after the wait's completed item. Search
        // these rows directly so a reused prefix cannot skip the new detail.
        index.commit_record(span.end, false)?;
        return Ok(());
    }
    let certified = if let Ok(Some(mut record)) = record {
        visibility.redact(source, span.start, &mut record);
        let mut left = MAX_RECORD_WORK - bytes;
        let mut certified = record.next_part.is_none();
        if let Ok(bodies) = bodies(source, &record) {
            for body in bodies {
                let string_span = body.source_range(span.clone())?;
                let cost = if body.document() {
                    if body.bytes > MAX_INDEX_BYTES as u64 {
                        certified = false;
                        continue;
                    }
                    // Line discovery and field proof reread at most the record,
                    // followed by one sparse pass over the selected value(s).
                    3 * bytes
                } else {
                    string_span
                        .as_ref()
                        .map_or(bytes, |field| field.span.end - field.span.start)
                };
                let Some(remaining) = left.checked_sub(cost) else {
                    certified = false;
                    break;
                };
                work.charge(cost)?;
                left = remaining;
                if body.document() {
                    let reference = FileContentRef {
                        generation: indexed.generation.to_owned(),
                        entry: record.id.clone(),
                        part: body.part,
                        position: position::file_position(
                            &source.file,
                            span.start,
                            indexed.observation.high_water,
                        )?,
                    };
                    certified &= cover_document(indexed, &reference, index, work, &mut left)?;
                    continue;
                }
                let projection = BodyProjection {
                    source,
                    record: &record.id,
                    span: span.clone(),
                    body,
                    string_span,
                };
                certified &= projection.cover(index, work)?;
            }
        } else {
            certified = false;
        }
        certified
    } else {
        matches!(record, Ok(None))
    };
    work.check()?;
    index.commit_record(span.end, certified)?;
    Ok(())
}

fn cover_document(
    indexed: &IndexedSource<'_>,
    reference: &FileContentRef,
    index: &mut IndexWriter,
    work: &mut Budget<'_>,
    left: &mut u64,
) -> Result<bool, Error> {
    let mut offset = 0;
    loop {
        // A window may decode part of both enclosing escape-safe checkpoints.
        let window_cost = 2 * 32 * 1024;
        let Some(remaining) = left.checked_sub(window_cost) else {
            return Ok(false);
        };
        work.charge(window_cost)?;
        *left = remaining;
        let projection = match document::read(
            indexed.documents,
            indexed.owner,
            indexed.source,
            reference,
            offset,
            work.cancel,
            document::Reader::Index,
        ) {
            Ok(projection) => projection,
            Err(Error::NotFound | Error::Busy | Error::Unavailable) => {
                work.check()?;
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        work.check()?;
        if projection.needs_context || projection.literal_body {
            return Ok(false);
        }
        let Some(text) = projection.text.filter(|text| !text.contains('\0')) else {
            return Ok(false);
        };
        if !text.is_empty() {
            let folded = FoldedText::new(&text);
            index.folded_chunk(folded.as_str())?;
        }
        let Some(next) = projection.next else {
            return Ok(true);
        };
        if next <= offset {
            return Ok(false);
        }
        offset = next;
    }
}
