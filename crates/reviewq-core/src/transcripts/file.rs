//! Bounded reads of an agent's own transcript file, proven to be the session's, independent of
//! a running agent.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::markdown::MarkdownScan;
use reviewq_protocol::ids::InputId;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

pub use locate::{FileSource, OpenKind, open, open_root, open_under, verify};

use reviewq_protocol::ids::ProviderId;

use super::content::FileContentRef;
use super::document;
use super::document::scan::{MAX_STEPS, ScanQuery};
use super::navigation::{Navigation, NavigationQuery};
use super::overview::PromptOverviewCheckpoint;
use super::page::{VisiblePage, VisiblePart, VisibleParts};
use super::plan::{Plan, PlanTask};
use super::result::FinalResponse;
use super::search::{SearchPage, SearchQuery, SourceObservation, index, large, scan};
use super::session::TranscriptSession;
use super::source::{FilePosition, Head, Position, SourceAnchor};
use crate::providers::agents::transcript::TranscriptFormat;
use crate::sessions::{ObservedAgentQuestion, QuestionForm};
use crate::{Error, WeakCore};

pub mod content;
pub mod documents;
pub mod json;
pub mod json_string;
pub mod locate;
pub mod navigation;
pub mod position;
pub mod positions;
pub mod read;
pub mod reader;
pub mod records;
pub mod watch;

/// The transcript format of each agent, found by the agent's ID.
pub type Formats = fn(&ProviderId) -> &'static dyn TranscriptFormat;

/// The file side of transcript reads: at most four reads and one search at a time, each on a
/// blocking thread that stops when its caller leaves.
pub struct FileTranscripts {
    formats: FormatSource,
    reads: Arc<Semaphore>,
    searches: Semaphore,
    large_records: Arc<Mutex<large::LargeRecords>>,
    search_index: Option<Arc<index::Acceleration>>,
    streams: content::Streams,
    documents: Arc<documents::Documents>,
}

impl FileTranscripts {
    pub fn new(formats: Formats) -> Self {
        Self::with_formats(FormatSource::Fixed(formats))
    }

    /// Core's file reads: each agent's format read from the installed providers, the search index,
    /// and an active large display body kept seekable in the private data `directory`.
    pub(crate) fn registered(core: WeakCore, directory: Option<PathBuf>) -> Self {
        let mut files = Self::with_formats(FormatSource::Registered(core.clone()));
        files.search_index = Some(Arc::new(index::Acceleration::new(core)));
        if let Some(directory) = directory {
            let large_records = Arc::new(Mutex::new(large::LargeRecords::new(directory)));
            let owner = Arc::downgrade(&large_records);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    let Some(records) = owner.upgrade() else {
                        break;
                    };
                    if let Ok(mut records) = records.try_lock() {
                        records.expire();
                    }
                }
            });
            files.large_records = large_records;
        }
        files
    }

    /// The transcript format of `agent`. `Unavailable` for core's reads before start-up
    /// installed the providers.
    pub(crate) fn format(
        &self,
        agent: &ProviderId,
    ) -> Result<&'static dyn TranscriptFormat, Error> {
        match &self.formats {
            FormatSource::Fixed(formats) => Ok(formats(agent)),
            FormatSource::Registered(core) => core.upgrade()?.providers()?.transcript_format(agent),
        }
    }

    /// Runs `inspect` on the session's located file in one of the read slots, waiting for its
    /// turn.
    pub fn inspect<T: Send + 'static>(
        &self,
        session: TranscriptSession,
        inspect: impl FnOnce(FileSource, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> BoxFuture<'_, Result<Option<T>, Error>> {
        Box::pin(async move {
            let permit = reviewq_utils::wait::owned_until(
                self.reads.clone(),
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            self.inspect_in(permit, session, inspect).await
        })
    }

    pub fn around(
        &self,
        session: TranscriptSession,
        id: InputId,
        anchor: Option<SourceAnchor>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Option<(VisiblePage, positions::Held)>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::around(&source, &id, anchor, limit, cancel)
        })
    }

    pub fn navigation(
        &self,
        session: TranscriptSession,
        query: NavigationQuery,
    ) -> BoxFuture<'_, Result<Option<Navigation>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::read(&source, query, cancel)
        })
    }

    pub fn extend_overview(
        &self,
        session: TranscriptSession,
        checkpoint: PromptOverviewCheckpoint,
        pinned_start: Option<FilePosition>,
    ) -> BoxFuture<'_, Result<Option<PromptOverviewCheckpoint>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::extend(&source, checkpoint, pinned_start, cancel)
        })
    }

    pub fn plan(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<FilePlan>, Error>> {
        let binding = session.binding.clone();
        self.inspect(session, move |source, cancel| {
            let tasks = source.format.plan_tasks(&binding, &source, cancel)?;
            Ok(match navigation::plan(&source, cancel)? {
                navigation::PlanWalk::Found(mut plan) => {
                    plan.tasks = tasks;
                    FilePlan::Found(plan)
                }
                navigation::PlanWalk::Stopped {
                    generation,
                    at,
                    error,
                } => FilePlan::Stopped {
                    generation,
                    at,
                    tasks,
                    error,
                },
            })
        })
    }

    /// Tests the stored plan rows at `offsets` in a read slot taken by `deadline`.
    pub fn plan_at(
        &self,
        session: TranscriptSession,
        (generation, range, offsets): (String, positions::Covered, Vec<u64>),
        deadline: Instant,
    ) -> BoxFuture<'_, Result<Option<positions::Tested<PlanEntry>>, Error>> {
        Box::pin(async move {
            let permit = reviewq_utils::wait::owned_until(self.reads.clone(), deadline).await?;
            self.inspect_in(permit, session, move |source, cancel| {
                navigation::plan_at(&source, &generation, &range, &offsets, cancel)
            })
            .await
        })
    }

    /// Tests the stored rows of each held parent in a read slot taken by `deadline`.
    pub fn prove(
        &self,
        session: TranscriptSession,
        generation: String,
        asks: Vec<positions::Ask>,
        deadline: Instant,
    ) -> BoxFuture<'_, Result<Option<Vec<positions::Proved>>, Error>> {
        Box::pin(async move {
            let permit = reviewq_utils::wait::owned_until(self.reads.clone(), deadline).await?;
            self.inspect_in(permit, session, move |source, cancel| {
                positions::prove(&source, &generation, &asks, cancel)
            })
            .await
        })
    }

    pub fn final_response(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<FinalResponse>, Error>> {
        self.inspect(session, move |source, cancel| {
            read::final_response(&source, cancel)
        })
    }

    /// The forms of the questions the session's agent asked through its answer tool: each of
    /// `known`, then the newest others the file holds, from `request` when the caller names
    /// one. While the file cannot be read, each of `known` shows as not proven.
    pub async fn agent_questions(
        &self,
        session: TranscriptSession,
        known: Vec<ObservedAgentQuestion>,
        request: Option<String>,
    ) -> Result<Vec<QuestionForm>, Error> {
        let unavailable: Vec<_> = known
            .iter()
            .map(ObservedAgentQuestion::unverified)
            .collect();
        match self
            .inspect(session, move |source, cancel| {
                source
                    .format
                    .agent_questions(&source, &known, request.as_deref(), cancel)
            })
            .await
        {
            Ok(Some(forms)) => Ok(forms),
            Ok(None) => Ok(unavailable),
            Err(_) if !unavailable.is_empty() => Ok(unavailable),
            Err(error) => Err(error),
        }
    }

    /// The form of the pending question `evidence`, proven against the session's file before
    /// it is answered.
    pub fn prove_agent_question(
        &self,
        session: TranscriptSession,
        evidence: ObservedAgentQuestion,
    ) -> BoxFuture<'_, Result<Option<QuestionForm>, Error>> {
        self.inspect(session, move |source, cancel| {
            source
                .format
                .prove_agent_question(&source, &evidence, cancel)
        })
    }

    pub fn watch(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<watch::FileWatch>, Error>> {
        self.inspect(session, move |source, _| watch::watch(source))
    }

    pub fn head(
        &self,
        session: TranscriptSession,
        previous: Option<SourceAnchor>,
    ) -> BoxFuture<'_, Result<Option<Head>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::head(&source, previous.as_ref(), cancel)
        })
    }

    /// `head` for a live stream's periodic check, which skips a turn with `Busy` when every
    /// read slot is taken rather than waiting for one.
    pub fn poll_head(
        &self,
        session: TranscriptSession,
        previous: Option<SourceAnchor>,
    ) -> BoxFuture<'_, Result<Option<Head>, Error>> {
        let Ok(permit) = self.reads.clone().try_acquire_owned() else {
            return Box::pin(async { Err(Error::Busy) });
        };
        self.inspect_in(permit, session, move |source, cancel| {
            navigation::head(&source, previous.as_ref(), cancel)
        })
    }

    pub fn page(
        &self,
        session: TranscriptSession,
        position: Position,
        limit: u16,
    ) -> BoxFuture<'_, Result<Option<(VisiblePage, positions::Held)>, Error>> {
        if !(1..=100).contains(&limit) {
            return Box::pin(async { Err(Error::InvalidRequest) });
        }
        self.inspect(session, move |source, cancel| {
            read::page(&source, position, limit, cancel)
        })
    }

    pub fn parts(
        &self,
        session: TranscriptSession,
        reference: FileContentRef,
        first: u16,
    ) -> BoxFuture<'_, Result<VisibleParts, Error>> {
        Box::pin(async move {
            self.inspect(session, move |source, cancel| {
                read::parts(&source, reference, first, cancel)
            })
            .await?
            .ok_or(Error::NotFound)
        })
    }

    /// At most `limit` bytes of the full text `reference` names, from `offset`; a held result
    /// is read once step 2 proved its call `restored`.
    pub fn content(
        &self,
        session: TranscriptSession,
        reference: FileContentRef,
        (offset, limit): (u64, u32),
        restored: Option<InputId>,
    ) -> BoxFuture<'_, Result<content::Streamed, Error>> {
        Box::pin(async move {
            if !(4..=65_536).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            let selected = reference.clone();
            let key = session.target.session_key().clone();
            let source = self
                .inspect(session, move |source, _| {
                    read::verify_content(&source, &selected)?;
                    Ok(source)
                })
                .await?
                .ok_or(Error::NotFound)?;
            self.streams
                .read(key, reference, source, (offset, limit as usize), restored)
                .await
        })
    }

    pub fn document(
        &self,
        session: TranscriptSession,
        reference: FileContentRef,
        query: document::Query,
    ) -> BoxFuture<'_, Result<document::Window, Error>> {
        Box::pin(async move {
            // One deadline for the place, the lock and the read slot, so together they wait
            // at most `LONG`.
            let deadline = tokio::time::Instant::now() + LONG;
            let claim = self
                .documents
                .claim(session.target.clone(), reference.clone(), deadline)
                .await?;
            let mut slot =
                reviewq_utils::wait::until(deadline, claim.handle.clone().lock_owned()).await?;
            // The read may outlive this call when it is cancelled, so it keeps the place
            // with the handle and gives both up together. Only a search waits for a place or
            // a document's lock while it holds a read slot, and one search runs at a time, so
            // waiting here for a read slot while holding both cannot close a cycle.
            let permit = reviewq_utils::wait::owned_until(self.reads.clone(), deadline).await?;
            self.inspect_in(permit, session, move |source, cancel| {
                let read = documents::read(&mut slot, &source, &reference, query, cancel);
                drop(slot);
                drop(claim);
                read
            })
            .await?
            .ok_or(Error::NotFound)
        })
    }

    /// Windows of the document `reference` names around `query.near`, from the scan kept for
    /// its text. The ask keeps the document's place across its steps; each step takes the
    /// document's lock, the scan's lock and a read slot, in that order and under one deadline,
    /// and gives them back when it ends, so a person's read of the same document waits at
    /// most one step.
    pub fn scan(
        &self,
        session: TranscriptSession,
        reference: FileContentRef,
        query: ScanQuery,
    ) -> BoxFuture<'_, Result<MarkdownScan, Error>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + LONG;
            let claim = self
                .documents
                .claim(session.target.clone(), reference.clone(), deadline)
                .await?;
            let entry = self.documents.scan_entry(&query.expected)?;
            for _ in 0..MAX_STEPS {
                let mut slot =
                    reviewq_utils::wait::until(deadline, claim.handle.clone().lock_owned()).await?;
                let mut scan =
                    reviewq_utils::wait::until(deadline, entry.clone().lock_owned()).await?;
                let permit = reviewq_utils::wait::owned_until(self.reads.clone(), deadline).await?;
                let (reference, query) = (reference.clone(), query.clone());
                let answer = self
                    .inspect_in(permit, session.clone(), move |source, cancel| {
                        documents::scan_step(
                            (&mut slot, &mut scan),
                            &source,
                            &reference,
                            &query,
                            cancel,
                        )
                    })
                    .await?
                    .ok_or(Error::NotFound)?;
                if let Some(answer) = answer {
                    return Ok(answer);
                }
            }
            let scan = reviewq_utils::wait::until(deadline, entry.lock_owned()).await?;
            documents::scan_behind(&scan, &query)
        })
    }

    pub fn search(
        &self,
        session: TranscriptSession,
        query: SearchQuery,
    ) -> BoxFuture<'_, Result<Option<SearchPage>, Error>> {
        Box::pin(async move {
            // One budget for every wait of the search: for the search slot and a read slot
            // here, and for a document's place and lock when its scan reaches one. It counts
            // only waiting, so the scan itself runs under its read budget and its stop flag,
            // which is set when the caller leaves.
            let budget = reviewq_utils::wait::Budget::new(LONG);
            let _slot = budget
                .spend_async(|deadline| {
                    reviewq_utils::wait::until(deadline, self.searches.acquire())
                })
                .await?
                .map_err(|_| Error::Unavailable)?;
            let permit = budget
                .spend_async(|deadline| {
                    reviewq_utils::wait::owned_until(self.reads.clone(), deadline)
                })
                .await?;
            let request = scan::Request {
                owner: session.target.clone(),
                query,
                waits: budget,
            };
            let large = self.large_records.clone();
            let index = self.search_index.clone();
            let documents = self.documents.clone();
            self.inspect_in(permit, session, move |source, stop| {
                // Only the expiry sweep shares this lock, and only for a moment.
                let mut large = large.lock().map_err(|_| Error::Internal)?;
                scan::read(
                    &source,
                    &request,
                    stop,
                    &mut large,
                    &documents,
                    index.as_deref(),
                )
            })
            .await
        })
    }

    pub fn confirm_search_hit(
        &self,
        session: TranscriptSession,
        observation: SourceObservation,
        reference: FileContentRef,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.inspect(session, move |source, _| {
                scan::confirm(&source, &observation, &reference)
            })
            .await?
            .ok_or(Error::CursorExpired)
        })
    }

    fn with_formats(formats: FormatSource) -> Self {
        Self {
            formats,
            reads: Arc::new(Semaphore::new(4)),
            searches: Semaphore::new(1),
            large_records: Arc::default(),
            search_index: None,
            streams: content::Streams::default(),
            documents: Arc::default(),
        }
    }

    /// Runs `inspect` like `inspect`, in a read slot the caller already holds.
    fn inspect_in<T: Send + 'static>(
        &self,
        permit: OwnedSemaphorePermit,
        session: TranscriptSession,
        inspect: impl FnOnce(FileSource, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> BoxFuture<'_, Result<Option<T>, Error>> {
        let format = self.format(session.binding.identity().provider());
        Box::pin(async move {
            let format = format?;
            let cancel = Cancel::new();
            let stopped = cancel.flag();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                locate::open(format, &session, &stopped)?
                    .map(|source| inspect(source, &stopped))
                    .transpose()
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }
}

/// A plan entry: the item and its plan part.
pub type PlanEntry = (InputId, VisiblePart);

/// The plan read from the agent's file: found, or stopped where today's walk stops, with the
/// tasks and the error today's read gives there.
pub enum FilePlan {
    Found(Plan),
    Stopped {
        generation: String,
        at: u64,
        tasks: Option<Vec<PlanTask>>,
        error: Error,
    },
}

/// Where the file reads find each agent's format: a fixed list, or core's agent registry.
enum FormatSource {
    Fixed(Formats),
    Registered(WeakCore),
}

/// Stops a blocking read when its caller leaves: the flag is set when this is dropped.
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// The flag the blocking read checks.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }

    /// `Unavailable` once the read was stopped.
    pub fn check(cancel: &AtomicBool) -> Result<(), Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    /// The same test inside `Read::read`, as an I/O error.
    pub fn check_io(cancel: &AtomicBool) -> io::Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Transcript read cancelled."));
        }
        Ok(())
    }
}

impl Default for Cancel {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
