//! Agent reads of Codex and Claude transcript files that the file engine in core does not
//! make: locating and proving their files, their opening rows, and Codex questions.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::sessions::{ObservedAsyncQuestion, QuestionForm};
use reviewq_core::transcripts::file::{Cancel, FileTranscripts, locate};
use reviewq_core::transcripts::{AsyncQuestionReads, TranscriptSession};

mod claude;
mod claude_questions;
mod claude_workflow;
mod codex_failure;
mod format;
mod identity;
mod locator;
mod proof;
mod questions;
mod records;
mod task_plan;
mod tools;
mod turn_metadata;
mod wait;

pub(crate) use claude::{claude_anchor, claude_confirm_prompt};
pub(crate) use claude_workflow::claude_workflow_opening;
use format::CODEX;
pub use format::transcript_format;
pub(crate) use locator::{
    claude_lead_source, inspect_claude_lead, verified_claude_child, verified_claude_source,
    verified_codex_source, verify_codex_live_source,
};
pub(crate) use proof::{codex_opening, codex_question_answered, codex_question_opening};
pub(crate) use turn_metadata::{
    codex_exact_turn_settings, codex_turn_settings, codex_turn_started,
};

/// The Codex questions read from a session's transcript file, in the file reads' slots.
pub struct CodexQuestionReads {
    file: Arc<FileTranscripts>,
}

impl CodexQuestionReads {
    pub fn new(file: Arc<FileTranscripts>) -> Self {
        Self { file }
    }
}

impl AsyncQuestionReads for CodexQuestionReads {
    fn async_questions(
        &self,
        session: TranscriptSession,
        known: Vec<ObservedAsyncQuestion>,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>, Error>> {
        Box::pin(async move {
            let unavailable: Vec<_> = known.iter().map(questions::unverified).collect();
            match self
                .file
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
        session: TranscriptSession,
        evidence: ObservedAsyncQuestion,
    ) -> BoxFuture<'_, Result<Option<QuestionForm>, Error>> {
        self.file.inspect(session, move |source, cancel| {
            questions::prove(&source, &evidence, cancel)
        })
    }
}

pub(crate) async fn observe_async_questions(
    session: TranscriptSession,
    started_at_ms: i64,
    known: Vec<ObservedAsyncQuestion>,
) -> Result<Vec<ObservedAsyncQuestion>, Error> {
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    tokio::task::spawn_blocking(move || match locate::open(&CODEX, &session, &cancel)? {
        Some(source) => questions::observe(&source, started_at_ms, &known, &cancel),
        None => Ok(Vec::new()),
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(crate) async fn locate_native_question_forms(
    session: TranscriptSession,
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
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    let lookup = tokio::task::spawn_blocking(move || {
        let source = locate::verify(
            &CODEX,
            &session.binding,
            session.parent.as_ref(),
            &path,
            &cancel,
        )?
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
    mut session: TranscriptSession,
    path: std::path::PathBuf,
    mut evidence: ObservedAsyncQuestion,
) -> Result<bool, Error> {
    if evidence.state != reviewq_core::sessions::QuestionStatus::Submitting {
        return Err(Error::PreconditionFailed);
    }
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    let source =
        reviewq_utils::fs::AbsolutePath::from_canonical(path).map_err(|_| Error::Conflict)?;
    if session.source.as_ref().is_some_and(|path| path != &source) {
        return Err(Error::Conflict);
    }
    session.source = Some(source);
    evidence.state = reviewq_core::sessions::QuestionStatus::Pending;
    tokio::task::spawn_blocking(move || {
        let source = locate::open(&CODEX, &session, &cancel)?.ok_or(Error::Unavailable)?;
        let form = questions::prove(&source, &evidence, &cancel)?;
        match form.state {
            reviewq_core::sessions::QuestionStatus::Pending
                if !form.questions.iter().any(|q| q.secret) =>
            {
                Ok(true)
            }
            reviewq_core::sessions::QuestionStatus::Answered => Ok(false),
            _ => Err(Error::Forbidden),
        }
    })
    .await
    .map_err(|_| Error::Unavailable)?
}
