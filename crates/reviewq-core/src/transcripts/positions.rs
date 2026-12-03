//! The stored positions of far records: where the rows that hold a tool call and the plan rows
//! of a transcript file lie, read back in the background from where a read's walk stopped, so
//! a later read finds a far call or plan without walking to it.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use reviewq_protocol::ids::SessionKey;
use tokio::sync::Semaphore;

use super::Transcripts;
use super::session::TranscriptSession;
use crate::Error;
use crate::transcripts::file::positions::{Covered, Mark, Targets};
pub(super) use restore::Lookback;

mod build;
mod restore;
mod rows;

/// What the stored positions answer for "the nearest row with this mark and key before a
/// byte".
#[derive(Debug)]
pub enum Lookup {
    /// The rows with the mark and key in the stored range that reaches the byte, newest first,
    /// at most eight. When every one is refused, ask again before the last.
    Rows { range: Covered, offsets: Vec<u64> },
    /// No such row down to byte 0.
    None,
    /// Not stored yet: a build would start from `from`.
    NotKnown { from: u64 },
}

/// The builds of stored positions: the sessions with one queued or running, and the one
/// permit only builds take.
pub(crate) struct Builds {
    queued: Mutex<HashSet<SessionKey>>,
    permit: Arc<Semaphore>,
}

impl Builds {
    pub(crate) fn new() -> Self {
        Self {
            queued: Mutex::default(),
            permit: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Transcripts<'_> {
    /// The rows with `mark` and `key` of the session's file of `generation` before byte
    /// `before`, as stored now. It never waits for a build.
    pub async fn positions(
        &self,
        session: &TranscriptSession,
        generation: &str,
        (mark, key): (Mark, &str),
        before: u64,
    ) -> Result<Lookup, Error> {
        let session = session.target.session_key().clone();
        let (generation, key) = (generation.to_owned(), key.to_owned());
        self.core
            .store()
            .read(move |db| rows::lookup(db, (session.as_str(), &generation), (mark, &key), before))
            .await
    }

    /// Asks for the positions below `from` in the session's file of `generation` to be
    /// stored, until a row of every target is passed. It returns at once; a build that stores
    /// anything ends with a `history` event for the session.
    pub fn request_positions(
        &self,
        session: TranscriptSession,
        generation: String,
        from: u64,
        targets: Targets,
    ) {
        build::request(self.core, session, generation, from, targets);
    }
}
