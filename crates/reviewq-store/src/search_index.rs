//! The full-text trigram index of one agent transcript: a separate SQLite file beside the
//! database that the process may discard at any time and rebuilds from the transcript.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::Error;
use crate::files::{DataDir, Stage, create_private};

const PAGE_BYTES: i64 = 4096;
const MAX_PAGES: i64 = 8192;
/// How long a published index unused by any reader is kept.
const AGE: Duration = Duration::from_secs(120);
/// How often the published index is checked against `AGE`.
const EXPIRY_TICK: Duration = Duration::from_secs(10);
const SCHEMA: &str = "
CREATE VIRTUAL TABLE postings USING fts5(folded, content='', columnsize=0,
  detail=none, tokenize='trigram case_sensitive 1');
CREATE TABLE locators (rowid INTEGER PRIMARY KEY, record INTEGER NOT NULL) STRICT;
CREATE TABLE coverage (start INTEGER PRIMARY KEY, first INTEGER NOT NULL,
  last INTEGER NOT NULL, certified INTEGER NOT NULL) STRICT;
CREATE INDEX gaps ON coverage(start) WHERE certified=0;
";

/// Disposable candidate coverage for one observed and authorized transcript: one published
/// index at a time, and at most one build.
pub struct SearchIndex {
    database: PathBuf,
    slot: Arc<Mutex<Slot>>,
}

impl SearchIndex {
    /// Starts the expiry loop, which ends when the index is dropped.
    pub(crate) fn new(data_dir: &DataDir) -> Self {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let owner = Arc::downgrade(&slot);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(EXPIRY_TICK).await;
                let Some(slot) = owner.upgrade() else { break };
                if let Ok(mut slot) = slot.try_lock() {
                    expire(&mut slot);
                }
            }
        });
        Self {
            database: data_dir.path().to_owned(),
            slot,
        }
    }

    /// A reader of the published index for the observation `key`, or `None`.
    pub fn reader(&self, key: [u8; 32], trigram: &str) -> Option<IndexReader> {
        let published = {
            let mut slot = self.slot.lock().ok()?;
            expire(&mut slot);
            let (used, ready) = slot.ready.as_mut()?;
            if ready.proof.observation != key {
                return None;
            }
            *used = Instant::now();
            ready.clone()
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let db = Connection::open_with_flags(&published.stage.database, flags).ok()?;
        db.execute_batch(
            "PRAGMA query_only=ON; PRAGMA cache_size=-2048; PRAGMA temp_store=MEMORY;",
        )
        .ok()?;
        Some(IndexReader {
            db,
            published,
            term: format!("\"{}\"", trigram.replace('"', "\"\"")),
        })
    }

    /// The published index's proof, when it covers `source`.
    pub fn proof(&self, source: [u8; 32]) -> Option<IndexProof> {
        let mut slot = self.slot.lock().ok()?;
        expire(&mut slot);
        slot.ready
            .as_ref()
            .map(|(_, ready)| ready.proof)
            .filter(|proof| proof.source == source)
    }

    /// Starts the one build: a fresh index, or the published one extended when `reuse` is its
    /// proof. `Busy` while another build runs or a reader holds the published index; `Stale`
    /// when `reuse` no longer names the published index.
    pub fn writer(&self, key: [u8; 32], reuse: Option<IndexProof>) -> Result<IndexWriter, Error> {
        let (claim, retained) = {
            let mut slot = self.slot.lock().map_err(|_| Error::Unavailable)?;
            expire(&mut slot);
            if slot.building
                || slot.ready.as_ref().is_some_and(|(_, ready)| {
                    Arc::strong_count(ready) > 1
                        || (ready.proof.observation == key && reuse != Some(ready.proof))
                })
            {
                return Err(Error::Busy);
            }
            if reuse.is_some_and(|expected| {
                slot.ready.as_ref().map(|(_, ready)| ready.proof) != Some(expected)
            }) {
                return Err(Error::Stale);
            }
            // Retain at most one database, including every open reader and build.
            let prior = slot.ready.take();
            let retained = if reuse.is_some() {
                Some(Arc::try_unwrap(prior.ok_or(Error::Stale)?.1).map_err(|_| Error::Busy)?)
            } else {
                None
            };
            slot.building = true;
            (Claim(self.slot.clone()), retained)
        };
        let (stage, covered) = if let Some(retained) = retained {
            (retained.stage, retained.proof.covered_through)
        } else {
            let path = AbsolutePath::from_canonical(self.database.clone())
                .map_err(|_| Error::Unavailable)?;
            let data_dir = DataDir::resolve(&path).map_err(|_| Error::Unavailable)?;
            let stage = data_dir.stage().map_err(|_| Error::Unavailable)?;
            create_private(&stage.database).map_err(|_| Error::Unavailable)?;
            (stage, 0)
        };
        let file = std::fs::File::open(&stage.database).map_err(|_| Error::Unavailable)?;
        if !reviewq_utils::fs::on_disk(&file).map_err(|_| Error::Unavailable)? {
            return Err(Error::Unavailable);
        }
        let db = Connection::open_with_flags(
            &stage.database,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(error)?;
        db.pragma_update(None, "page_size", PAGE_BYTES)
            .map_err(error)?;
        db.pragma_update(None, "max_page_count", MAX_PAGES)
            .map_err(error)?;
        let mode: String = db
            .query_row("PRAGMA journal_mode=MEMORY", [], |row| row.get(0))
            .map_err(error)?;
        let pages: i64 = db
            .pragma_query_value(None, "max_page_count", |row| row.get(0))
            .map_err(error)?;
        let page_size: i64 = db
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(error)?;
        if mode != "memory" || pages != MAX_PAGES || page_size != PAGE_BYTES {
            return Err(Error::Unavailable);
        }
        db.execute_batch("PRAGMA cache_size=-2048; PRAGMA temp_store=MEMORY;")
            .map_err(error)?;
        if reuse.is_none() {
            db.execute_batch(SCHEMA).map_err(error)?;
        }
        let next_row = db
            .query_row("SELECT COALESCE(MAX(rowid)+1,1) FROM locators", [], |row| {
                row.get(0)
            })
            .map_err(error)?;
        Ok(IndexWriter {
            key,
            claim,
            stage,
            db,
            next_row,
            pending: None,
            covered,
        })
    }
}

/// A read-only connection to the published index.
pub struct IndexReader {
    db: Connection,
    published: Arc<Published>,
    term: String,
}

impl IndexReader {
    pub fn covered_through(&self) -> u64 {
        self.published.proof.covered_through
    }

    /// Returns an inclusive search position. Uncertified records remain candidates.
    pub fn next(&self, record: u64, reverse: bool) -> Result<Option<u64>, Error> {
        let record = i64::try_from(record).map_err(|_| Error::Internal)?;
        let (edge, bound, sort) = if reverse {
            ("last", "<=", "DESC")
        } else {
            ("first", ">=", "ASC")
        };
        let row = self.db.query_row(&format!("SELECT {edge} FROM coverage WHERE start {bound} ?1 AND first<=last ORDER BY start {sort} LIMIT 1"),
            [record], |row| row.get::<_, i64>(0)).optional().map_err(error)?;
        let candidate = if let Some(row) = row {
            let found = self.db.query_row(&format!("SELECT rowid FROM postings WHERE postings MATCH ?1 AND rowid {bound} ?2 ORDER BY rowid {sort} LIMIT 1"),
                params![self.term,row], |row| row.get::<_, i64>(0)).optional().map_err(error)?;
            found
                .map(|row| {
                    self.db
                        .query_row("SELECT record FROM locators WHERE rowid=?1", [row], |row| {
                            row.get::<_, i64>(0)
                        })
                })
                .transpose()
                .map_err(error)?
        } else {
            None
        };
        let gap = self.db.query_row(&format!("SELECT start FROM coverage WHERE certified=0 AND start {bound} ?1 ORDER BY start {sort} LIMIT 1"),
            [record], |row| row.get::<_, i64>(0)).optional().map_err(error)?;
        let next = match (candidate, gap) {
            (Some(hit), Some(gap)) if reverse => Some(hit.max(gap)),
            (Some(hit), Some(gap)) => Some(hit.min(gap)),
            (hit, gap) => hit.or(gap),
        };
        next.map(|value| u64::try_from(value).map_err(|_| Error::Unavailable))
            .transpose()
    }
}

/// The one build in progress.
pub struct IndexWriter {
    key: [u8; 32],
    claim: Claim,
    stage: Stage,
    db: Connection,
    next_row: i64,
    pending: Option<(i64, i64)>,
    covered: u64,
}

impl IndexWriter {
    pub fn covered_through(&self) -> u64 {
        self.covered
    }

    pub fn begin_record(&mut self, start: u64) -> Result<(), Error> {
        if self.pending.is_some() || self.covered != start {
            return Err(Error::Internal);
        }
        self.db.execute_batch("BEGIN").map_err(error)?;
        self.pending = Some((
            i64::try_from(start).map_err(|_| Error::Internal)?,
            self.next_row,
        ));
        Ok(())
    }

    pub fn folded_chunk(&mut self, folded: &str) -> Result<(), Error> {
        let (start, _) = self.pending.ok_or(Error::Internal)?;
        self.db
            .execute(
                "INSERT INTO postings(rowid,folded) VALUES(?1,?2)",
                params![self.next_row, folded],
            )
            .map_err(error)?;
        self.db
            .execute(
                "INSERT INTO locators(rowid,record) VALUES(?1,?2)",
                params![self.next_row, start],
            )
            .map_err(error)?;
        self.next_row += 1;
        Ok(())
    }

    pub fn commit_record(&mut self, end: u64, certified: bool) -> Result<(), Error> {
        let (start, first) = self.pending.ok_or(Error::Internal)?;
        if i64::try_from(end).map_err(|_| Error::Internal)? <= start {
            return Err(Error::Internal);
        }
        self.db
            .execute(
                "INSERT INTO coverage(start,first,last,certified) VALUES(?1,?2,?3,?4)",
                params![start, first, self.next_row - 1, certified],
            )
            .map_err(error)?;
        self.db.execute_batch("COMMIT").map_err(error)?;
        self.pending = None;
        self.covered = end;
        Ok(())
    }

    /// Publishes only complete coverage, and discards the current uncommitted record.
    pub fn publish(self, proof: IndexProof) -> Result<(), Error> {
        let Self {
            key,
            claim,
            stage,
            db,
            covered,
            ..
        } = self;
        if proof.observation != key || proof.covered_through != covered {
            return Err(Error::Internal);
        }
        if !db.is_autocommit() {
            db.execute_batch("ROLLBACK").map_err(error)?;
        }
        db.close().map_err(|(_, problem)| error(problem))?;
        let mut slot = claim.0.lock().map_err(|_| Error::Unavailable)?;
        slot.ready = Some((Instant::now(), Arc::new(Published { proof, stage })));
        Ok(())
    }
}

/// What a published index covers, and of which observation of which source.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct IndexProof {
    pub source: [u8; 32],
    pub observation: [u8; 32],
    pub high_water: u64,
    pub covered_through: u64,
    pub prefix_hash: [u8; 32],
    pub capped: bool,
}

#[derive(Default)]
struct Slot {
    building: bool,
    ready: Option<(Instant, Arc<Published>)>,
}

struct Published {
    proof: IndexProof,
    stage: Stage,
}

/// The build's hold on the slot, released when the build ends either way.
struct Claim(Arc<Mutex<Slot>>);

impl Drop for Claim {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.lock() {
            slot.building = false;
        }
    }
}

fn expire(slot: &mut Slot) {
    if slot
        .ready
        .as_ref()
        .is_some_and(|(used, ready)| used.elapsed() >= AGE && Arc::strong_count(ready) == 1)
    {
        slot.ready.take();
    }
}

fn error(problem: rusqlite::Error) -> Error {
    if problem.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        Error::Full
    } else {
        Error::Unavailable
    }
}
