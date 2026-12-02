//! Bounded reads of proven native persistence, independent of a running host.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::history::search::{HistorySearch, SearchPage, SourceObservation};
use reviewq_core::history::{
    FileContentRef, HistorySession, NativeContent, NativeFinalResponse, NativeHead,
    NativeHistoryPage, NativeHistoryReader, NativeNavigation, NativePlan, NativePosition,
    NavigationQuery, SourceAnchor,
};
use reviewq_core::hosts::{ObservedAsyncQuestion, QuestionForm};
use reviewq_protocol::ids::InputId;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod claude;
mod claude_questions;
mod claude_workflow;
mod codex_failure;
mod content;
mod documents;
mod file;
mod identity;
mod locator;
mod native_string;
mod navigation;
mod proof;
mod questions;
mod reader;
mod records;
mod search;
mod task_plan;
pub(crate) mod tools;
mod turn_metadata;
mod wait;
mod watch;

pub(crate) use claude::{claude_anchor, claude_confirm_prompt};
pub(crate) use claude_workflow::claude_workflow_opening;
pub(crate) use locator::{
    claude_lead_source, inspect_claude_lead, verified_claude_child, verified_claude_source,
    verified_codex_source, verify_codex_live_source,
};
pub(crate) use proof::{codex_opening, codex_question_answered, codex_question_opening};
pub(crate) use turn_metadata::{
    codex_exact_turn_settings, codex_turn_settings, codex_turn_started,
};

pub struct FileHistory {
    reads: Arc<Semaphore>,
    searches: Semaphore,
    large_records: Arc<Mutex<search::LargeRecords>>,
    search_index: Option<Arc<search::Acceleration>>,
    streams: content::Streams,
    documents: Arc<documents::Documents>,
}

impl Default for FileHistory {
    fn default() -> Self {
        Self {
            reads: Arc::new(Semaphore::new(4)),
            searches: Semaphore::new(1),
            large_records: Arc::default(),
            search_index: None,
            streams: content::Streams::default(),
            documents: Arc::default(),
        }
    }
}

pub(crate) struct Cancel(pub(crate) Arc<AtomicBool>);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl FileHistory {
    pub fn with_search_index(
        mut self,
        index: Arc<dyn reviewq_core::history::search::index::SearchIndex>,
    ) -> Self {
        self.search_index = Some(Arc::new(search::Acceleration::new(index)));
        self
    }

    /// Keep an active large display body seekable in the private service profile.
    pub fn with_search_profile(directory: PathBuf) -> Self {
        let large_records = Arc::new(Mutex::new(search::LargeRecords::new(directory)));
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
        Self {
            large_records,
            ..Self::default()
        }
    }

    /// Runs `inspect` on the session's located source in one of the read slots, waiting for
    /// its turn.
    fn inspect<T: Send + 'static>(
        &self,
        session: HistorySession,
        inspect: impl FnOnce(locator::Source, &AtomicBool) -> Result<T, Error> + Send + 'static,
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

    /// Runs `inspect` like `inspect`, in a read slot the caller already holds.
    fn inspect_in<T: Send + 'static>(
        &self,
        permit: OwnedSemaphorePermit,
        session: HistorySession,
        inspect: impl FnOnce(locator::Source, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> BoxFuture<'_, Result<Option<T>, Error>> {
        Box::pin(async move {
            let cancel = Cancel(Arc::new(AtomicBool::new(false)));
            let stopped = cancel.0.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                locator::locate(&session, &stopped)?
                    .map(|source| inspect(source, &stopped))
                    .transpose()
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }
}

impl NativeHistoryReader for FileHistory {
    fn around(
        &self,
        session: HistorySession,
        id: InputId,
        anchor: Option<SourceAnchor>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Option<NativeHistoryPage>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::around(&source, &id, anchor, limit, cancel)
        })
    }

    fn navigation(
        &self,
        session: HistorySession,
        query: NavigationQuery,
    ) -> BoxFuture<'_, Result<Option<NativeNavigation>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::read(&source, query, cancel)
        })
    }

    fn extend_overview(
        &self,
        session: HistorySession,
        checkpoint: reviewq_core::history::PromptOverviewCheckpoint,
        pinned_start: Option<reviewq_core::history::FilePosition>,
    ) -> BoxFuture<'_, Result<Option<reviewq_core::history::PromptOverviewCheckpoint>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::extend(&source, checkpoint, pinned_start, cancel)
        })
    }

    fn plan(&self, session: HistorySession) -> BoxFuture<'_, Result<Option<NativePlan>, Error>> {
        let binding = session.binding.clone();
        self.inspect(session, move |source, cancel| {
            let tasks = task_plan::read(&binding, &source, cancel)?;
            let mut plan = navigation::plan(&source, cancel).or_else(|error| {
                if tasks.is_some() && error == Error::Unavailable {
                    Ok(NativePlan {
                        generation: file::generation(&source)?,
                        entry: None,
                        tasks: None,
                    })
                } else {
                    Err(error)
                }
            })?;
            plan.tasks = tasks;
            Ok(plan)
        })
    }

    fn final_response(
        &self,
        session: HistorySession,
    ) -> BoxFuture<'_, Result<Option<NativeFinalResponse>, Error>> {
        self.inspect(session, move |source, cancel| {
            file::final_response(&source, cancel)
        })
    }

    fn async_questions(
        &self,
        session: HistorySession,
        known: Vec<ObservedAsyncQuestion>,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>, Error>> {
        Box::pin(async move {
            let unavailable: Vec<_> = known.iter().map(questions::unverified).collect();
            match self
                .inspect(session, move |source, cancel| {
                    questions::read(&source, &known, request.as_deref(), cancel)
                })
                .await
            {
                Ok(Some(forms)) => Ok(forms),
                Ok(None) => Ok(unavailable),
                Err(_) if !unavailable.is_empty() => Ok(unavailable),
                Err(error) => Err(error),
            }
        })
    }

    fn prove_async_question(
        &self,
        session: HistorySession,
        evidence: ObservedAsyncQuestion,
    ) -> BoxFuture<'_, Result<Option<QuestionForm>, Error>> {
        self.inspect(session, move |source, cancel| {
            questions::prove(&source, &evidence, cancel)
        })
    }

    fn watch(
        &self,
        session: HistorySession,
    ) -> BoxFuture<'_, Result<Option<Box<dyn reviewq_core::history::NativeHistoryWatch>>, Error>>
    {
        self.inspect(session, move |source, _| watch::watch(source))
    }

    fn head(
        &self,
        session: HistorySession,
        previous: Option<SourceAnchor>,
    ) -> BoxFuture<'_, Result<Option<NativeHead>, Error>> {
        self.inspect(session, move |source, cancel| {
            navigation::head(&source, previous.as_ref(), cancel)
        })
    }

    fn poll_head(
        &self,
        session: HistorySession,
        previous: Option<SourceAnchor>,
    ) -> BoxFuture<'_, Result<Option<NativeHead>, Error>> {
        let Ok(permit) = self.reads.clone().try_acquire_owned() else {
            return Box::pin(async { Err(Error::Busy) });
        };
        self.inspect_in(permit, session, move |source, cancel| {
            navigation::head(&source, previous.as_ref(), cancel)
        })
    }

    fn page(
        &self,
        session: HistorySession,
        position: NativePosition,
        limit: u16,
    ) -> BoxFuture<'_, Result<Option<NativeHistoryPage>, Error>> {
        Box::pin(async move {
            if !(1..=100).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            let permit = reviewq_utils::wait::owned_until(
                self.reads.clone(),
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            let cancel = Cancel(Arc::new(AtomicBool::new(false)));
            let stopped = cancel.0.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let Some(source) = locator::locate(&session, &stopped)? else {
                    return Ok(None);
                };
                file::page(&source, position, limit, &stopped).map(Some)
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }
    fn parts(
        &self,
        session: HistorySession,
        reference: FileContentRef,
        first: u16,
    ) -> BoxFuture<'_, Result<reviewq_core::history::NativeParts, Error>> {
        Box::pin(async move {
            self.inspect(session, move |source, cancel| {
                file::parts(&source, reference, first, cancel)
            })
            .await?
            .ok_or(Error::NotFound)
        })
    }

    fn content(
        &self,
        session: HistorySession,
        reference: FileContentRef,
        offset: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<NativeContent, Error>> {
        Box::pin(async move {
            if !(4..=65_536).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            let selected = reference.clone();
            let key = session.target.session_key().clone();
            let source = self
                .inspect(session, move |source, _| {
                    file::verify_content(&source, &selected)?;
                    Ok(source)
                })
                .await?
                .ok_or(Error::NotFound)?;
            self.streams
                .read(key, reference, source, offset, limit as usize)
                .await
        })
    }

    fn document(
        &self,
        session: HistorySession,
        reference: FileContentRef,
        query: reviewq_core::history::document::Query,
    ) -> BoxFuture<'_, Result<reviewq_core::history::document::Window, Error>> {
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

    fn search(
        &self,
        session: HistorySession,
        query: HistorySearch,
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
            let request = search::Request {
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
                search::read(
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

    fn confirm_search_hit(
        &self,
        session: HistorySession,
        observation: SourceObservation,
        reference: FileContentRef,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.inspect(session, move |source, _| {
                search::confirm(&source, &observation, &reference)
            })
            .await?
            .ok_or(Error::CursorExpired)
        })
    }
}

pub(crate) async fn observe_async_questions(
    session: HistorySession,
    started_at_ms: i64,
    known: Vec<ObservedAsyncQuestion>,
) -> Result<Vec<ObservedAsyncQuestion>, Error> {
    let stopped = Cancel(Arc::new(AtomicBool::new(false)));
    let cancel = stopped.0.clone();
    tokio::task::spawn_blocking(move || match locator::locate(&session, &cancel)? {
        Some(source) => questions::observe(&source, started_at_ms, &known, &cancel),
        None => Ok(Vec::new()),
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(crate) async fn locate_native_question_forms(
    session: HistorySession,
    path: PathBuf,
    forms: &mut [QuestionForm],
) {
    let wanted = forms
        .iter()
        .map(|form| (form.turn.clone(), form.item.clone()))
        .collect::<Vec<_>>();
    if wanted.is_empty()
        || session
            .source
            .as_ref()
            .is_some_and(|source| source.as_path() != path)
    {
        return;
    }
    let stopped = Cancel(Arc::new(AtomicBool::new(false)));
    let cancel = stopped.0.clone();
    let lookup = tokio::task::spawn_blocking(move || {
        let source = locator::verify(&session.binding, session.parent.as_ref(), &path, &cancel)?
            .ok_or(Error::NotFound)?;
        questions::native_locations(&source, &wanted, &cancel)
    });
    if let Ok(Ok(mut found)) = lookup.await {
        for form in forms {
            form.locator = found.remove(&(form.turn.clone(), form.item.clone()));
        }
    }
}

pub(crate) async fn verify_pending_async_question(
    mut session: HistorySession,
    path: std::path::PathBuf,
    mut evidence: ObservedAsyncQuestion,
) -> Result<bool, Error> {
    if evidence.state != reviewq_core::hosts::QuestionStatus::Submitting {
        return Err(Error::PreconditionFailed);
    }
    let stopped = Cancel(Arc::new(AtomicBool::new(false)));
    let cancel = stopped.0.clone();
    let source =
        reviewq_utils::fs::AbsolutePath::from_canonical(path).map_err(|_| Error::Conflict)?;
    if session.source.as_ref().is_some_and(|path| path != &source) {
        return Err(Error::Conflict);
    }
    session.source = Some(source);
    evidence.state = reviewq_core::hosts::QuestionStatus::Pending;
    tokio::task::spawn_blocking(move || {
        let source = locator::locate(&session, &cancel)?.ok_or(Error::Unavailable)?;
        let form = questions::prove(&source, &evidence, &cancel)?;
        match form.state {
            reviewq_core::hosts::QuestionStatus::Pending
                if !form.questions.iter().any(|q| q.secret) =>
            {
                Ok(true)
            }
            reviewq_core::hosts::QuestionStatus::Answered => Ok(false),
            _ => Err(Error::Forbidden),
        }
    })
    .await
    .map_err(|_| Error::Unavailable)?
}
