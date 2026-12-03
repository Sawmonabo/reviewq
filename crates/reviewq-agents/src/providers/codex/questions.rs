//! The questions Codex asks, as its transcript and its connection write them.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::AgentQuestions;
use reviewq_core::retry::until_recorded;
use reviewq_core::sessions::visible;
use reviewq_core::sessions::{
    Question, QuestionAccess, QuestionAdmission, QuestionAnswer, QuestionForm, QuestionKey,
    QuestionOption, QuestionReceipt,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::tools::deadlines::LONG;
use serde::Deserialize;

use super::Codex;
use super::connection::AnswerError;
use super::session::{Thread, ThreadState, TurnState, canonical_cwd};
use super::transcript::{self, proof};

use crate::providers::codex::descriptor::DESCRIPTOR;

pub(super) mod live;

const MAX_QUESTIONS: usize = 16;
const MAX_OPTIONS: usize = 32;
pub(crate) const ASYNC_FORM_BYTES: u64 = 48 * 1024;
pub(crate) const QUESTION_TOOL: &str = "request_user_input";

#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct AsyncQuestions(AsyncQuestionList);

impl AsyncQuestions {
    pub(crate) fn project(self) -> Option<Vec<Question>> {
        match self.0 {
            AsyncQuestionList::Titled(values) => project_titled(values),
            AsyncQuestionList::Structured(values) => project_questions(values),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AsyncQuestionList {
    Titled(Vec<TitledQuestion>),
    Structured(Vec<ToolQuestion>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TitledQuestion {
    title: String,
    options: Option<Vec<String>>,
    #[serde(default, alias = "is_secret")]
    is_secret: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolQuestion {
    id: String,
    header: String,
    question: String,
    options: Option<Vec<ToolOption>>,
    #[serde(default, alias = "is_other")]
    is_other: bool,
    #[serde(default, alias = "is_secret")]
    is_secret: bool,
}

#[derive(Deserialize)]
struct ToolOption {
    label: String,
    description: String,
}

impl AgentQuestions for Codex {
    fn supports_questions(
        &self,
        identity: &reviewq_core::providers::agents::identity::AgentIdentity,
    ) -> bool {
        identity.agent_home() == &self.home && DESCRIPTOR.owns(identity.provider())
    }

    fn questions(
        &self,
        access: QuestionAccess,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>, Error>> {
        Box::pin(async move {
            let session = access.session();
            let identity = session.binding.identity();
            if identity.agent_home() != &self.home || !DESCRIPTOR.owns(identity.provider()) {
                return Err(Error::NotFound);
            }
            let mut forms = self
                .connection
                .questions(identity.agent_session_id().as_str(), request.as_deref())?;
            // A remembered socket handle can only describe the currently bound cwd and lineage.
            // Durable receipts below remain readable with their independently verified file.
            let live_path = if forms.is_empty() {
                None
            } else {
                match self.question_thread(session, false).await {
                    Ok(thread) => thread.path,
                    Err(_) => {
                        forms.clear();
                        None
                    }
                }
            };
            let focused = request.is_some();
            let receipts = access.attempts(request).await?;
            let mut active = receipts
                .iter()
                .filter(|receipt| needs_question_proof(receipt, focused))
                .take(2)
                .count();
            let verify = if active != 0 {
                self.question_proofs.try_acquire().ok()
            } else {
                None
            };
            let saved_path = session
                .source
                .as_ref()
                .map(|source| source.as_path().to_owned());
            let path = saved_path.or(live_path);
            let path = if verify.is_some() && path.is_none() {
                self.question_readback_path(session).await
            } else {
                path
            };
            for mut receipt in receipts {
                let form = forms.iter_mut().find(|form| receipt.matches(form));
                if needs_question_proof(&receipt, focused)
                    && active != 0
                    && let Some(path) = &path
                {
                    active -= 1;
                    self.reconcile_question(&access, &mut receipt, path.clone())
                        .await?;
                }
                match form {
                    Some(form) => {
                        if !(receipt.state == QuestionState::Unavailable
                            && form.state == QuestionState::Pending)
                        {
                            form.state = display_status(receipt.state, Some(form.state));
                        }
                    }
                    None => {
                        let mut form = receipt.form();
                        form.state = display_status(receipt.state, None);
                        forms.push(form);
                    }
                }
            }
            forms.sort_by_key(|form| {
                !matches!(
                    form.state,
                    QuestionState::Pending | QuestionState::Submitting
                )
            });
            forms.truncate(8);
            let lookup = verify.or_else(|| self.question_proofs.try_acquire().ok());
            if let (Some(_permit), Some(path)) = (lookup, path) {
                transcript::questions::locate_question_forms(session.clone(), path, &mut forms)
                    .await;
            }
            Ok(forms)
        })
    }

    fn answer_question(
        &self,
        answer: QuestionAnswer,
    ) -> BoxFuture<'_, Result<QuestionForm, Error>> {
        // One deadline for the whole answer: the answer must be written by then, the waits for
        // a place, for the reservation and for its check included.
        let write_by = tokio::time::Instant::now() + LONG;
        Box::pin(async move {
            if answer.identity().agent_home() != &self.home
                || !DESCRIPTOR.owns(answer.identity().provider())
            {
                return Err(Error::NotFound);
            }
            let digest = answer.digest()?;
            if let Some(mut saved) = answer.replay(digest).await? {
                answer.check_address(&saved.key.request, &saved.key.turn, &saved.key.item)?;
                if needs_question_proof(&saved, true)
                    && let Ok(_permit) = self.question_proofs.try_acquire()
                    && let Some(path) = self.question_readback_path(answer.session()).await
                {
                    self.reconcile_question(&answer.access, &mut saved, path)
                        .await?;
                }
                return self.receipt_form(&answer.access, saved);
            }
            let forms = self.connection.questions(
                answer.identity().agent_session_id().as_str(),
                Some(&answer.request),
            )?;
            let Some(form) = forms.into_iter().next() else {
                return Err(Error::NotFound);
            };
            answer.check_address(&form.request, &form.turn, &form.item)?;
            if form.state != QuestionState::Pending {
                return Ok(form);
            }
            let secret = answer.validate(&form)?;
            let _permit = reviewq_utils::wait::permit_until(
                &self.question_proofs,
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            let session = answer.session();
            let thread = self.question_thread(session, true).await?;
            if form.blocking {
                if !matches!(thread.status, ThreadState::Active { .. }) {
                    return Err(Error::Conflict);
                }
                let page = self.turns(&thread.id, None, false, 1, false).await?;
                if !page.data.first().is_some_and(|turn| {
                    turn.id == form.turn.as_str() && turn.status == TurnState::InProgress
                }) {
                    return Err(Error::Conflict);
                }
            }
            let path = thread.path.ok_or(Error::Unavailable)?;
            // An earlier answer closed without proof may have arrived although Codex still
            // shows the question waiting. Its transcript proof runs first, so one that arrived
            // is recorded answered, and the store then refuses to reserve this one.
            for mut earlier in answer.access.attempts(Some(form.request.clone())).await? {
                if earlier.state == QuestionState::Closed
                    && earlier.digest.is_some()
                    && earlier.matches(&form)
                {
                    self.reconcile_question(&answer.access, &mut earlier, path.clone())
                        .await?;
                }
            }
            let anchor = proof::codex_question_opening(
                session.clone(),
                path,
                form.item.as_str().to_owned(),
                form.turn.clone(),
            )
            .await?;
            let attempted = QuestionReceipt {
                attempt_id: uuid::Uuid::new_v4()
                    .to_string()
                    .parse()
                    .map_err(|_| Error::Internal)?,
                key: QuestionKey {
                    request: form.request.clone(),
                    turn: form.turn.clone(),
                    item: form.item.clone(),
                    anchor,
                },
                blocking: form.blocking,
                state: QuestionState::Submitting,
                digest: (!secret).then_some(digest),
            };
            // A full queue waits its turn; one that stays full refuses before anything is
            // reserved, so it never settles an answer that was not tried. From the reservation
            // on, the answer runs in a task of its own that its caller only waits for, so a
            // caller that stops waiting never leaves a reserved answer unsettled.
            let slot = self.connection.answer_slot(write_by).await?;
            let answered = tokio::spawn(answer_in_slot(slot, answer, form, attempted));
            match answered.await.map_err(|_| Error::Unavailable)?? {
                Answered::Existing(existing) => {
                    let (access, receipt) = *existing;
                    self.receipt_form(&access, receipt)
                }
                Answered::Form(form) => Ok(form),
            }
        })
    }

    /// One read of the rollout: answered when it holds the call's output for this answer.
    fn settle_answer(
        &self,
        access: QuestionAccess,
        receipt: QuestionReceipt,
    ) -> BoxFuture<'_, QuestionState> {
        Box::pin(async move {
            let Some(path) = self.question_readback_path(access.session()).await else {
                return QuestionState::Closed;
            };
            let read = proof::codex_question_answered(
                access.session().clone(),
                path,
                receipt.key,
                receipt.digest,
            )
            .await;
            match read {
                Ok(Some(QuestionState::Answered)) => QuestionState::Answered,
                _ => QuestionState::Closed,
            }
        })
    }
}

/// How an answer sent in its slot ended.
enum Answered {
    /// Another request reserved this submission first.
    Existing(Box<(QuestionAccess, QuestionReceipt)>),
    Form(QuestionForm),
}

impl Codex {
    async fn question_thread(
        &self,
        session: &TranscriptSession,
        active: bool,
    ) -> Result<Thread, Error> {
        let thread = self
            .read_thread(session.binding.identity().agent_session_id())
            .await?;
        let cwd_matches = if active {
            canonical_cwd(thread.cwd.clone()).await? == *session.binding.cwd()
        } else {
            super::session::retained_cwd(&thread, session.binding.cwd()).await?
        };
        if !cwd_matches
            || thread.parent_thread_id.as_deref()
                != session
                    .parent
                    .as_ref()
                    .map(|parent| parent.session_id.as_str())
        {
            return Err(Error::Conflict);
        }
        Ok(thread)
    }

    async fn question_readback_path(&self, session: &TranscriptSession) -> Option<PathBuf> {
        if let Some(path) = &session.source {
            return Some(path.as_path().to_owned());
        }
        self.question_thread(session, false)
            .await
            .ok()
            .and_then(|thread| thread.path)
    }

    fn receipt_form(
        &self,
        access: &QuestionAccess,
        receipt: QuestionReceipt,
    ) -> Result<QuestionForm, Error> {
        let forms = self.connection.questions(
            access
                .session()
                .binding
                .identity()
                .agent_session_id()
                .as_str(),
            Some(&receipt.key.request),
        )?;
        let live = forms.into_iter().find(|form| receipt.matches(form));
        let state = display_status(receipt.state, live.as_ref().map(|form| form.state));
        Ok(QuestionForm {
            state,
            ..live.unwrap_or_else(|| receipt.form())
        })
    }

    async fn reconcile_question(
        &self,
        access: &QuestionAccess,
        receipt: &mut QuestionReceipt,
        path: PathBuf,
    ) -> Result<(), Error> {
        if let Ok(Some(state)) = proof::codex_question_answered(
            access.session().clone(),
            path,
            receipt.key.clone(),
            receipt.digest,
        )
        .await
        {
            access.settle(receipt, state).await?;
            receipt.state = state;
        }
        Ok(())
    }
}

pub(crate) fn project_questions(input: Vec<ToolQuestion>) -> Option<Vec<Question>> {
    if input.is_empty() || input.len() > MAX_QUESTIONS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut questions = Vec::with_capacity(input.len());
    for question in input {
        if !visible(&question.id, 256, false)
            || !seen.insert(question.id.clone())
            || !visible(&question.header, 1024, false)
            || !visible(&question.question, 8192, true)
        {
            return None;
        }
        let options = question.options.unwrap_or_default();
        if options.len() > MAX_OPTIONS {
            return None;
        }
        let mut seen = HashSet::new();
        let mut projected = Vec::with_capacity(options.len());
        for option in options {
            if !visible(&option.label, 1024, false)
                || !seen.insert(option.label.clone())
                || option.description.len() > 4096
            {
                return None;
            }
            projected.push(QuestionOption {
                label: option.label,
                description: option.description,
                preview: None,
            });
        }
        questions.push(Question {
            id: question.id,
            header: question.header,
            prompt: question.question,
            options: projected,
            allows_other: question.is_other,
            secret: question.is_secret,
            multi_select: false,
        });
    }
    Some(questions)
}

/// Reserves `attempted`, sends the answer in `slot` and settles the reservation when the
/// answer was not sent or may have been. The settle is made by `until_recorded`, so a busy
/// store never leaves the question locked by an attempt that is over.
async fn answer_in_slot(
    slot: super::connection::AnswerSlot,
    answer: QuestionAnswer,
    form: QuestionForm,
    attempted: QuestionReceipt,
) -> Result<Answered, Error> {
    let receipt = match answer.reserve(attempted).await? {
        QuestionAdmission::Existing(receipt) => {
            return Ok(Answered::Existing(Box::new((
                answer.access.clone(),
                receipt,
            ))));
        }
        QuestionAdmission::Reserved(receipt) => receipt,
    };
    let access = answer.access.clone();
    let (settled, current) = match slot.answer(answer, form.clone()).await {
        Ok(current) if current.state == QuestionState::Unavailable => {
            (Some(QuestionState::Unavailable), current)
        }
        Ok(current) => (None, current),
        Err(AnswerError::BeforeSend) => {
            let state = QuestionState::Unavailable;
            (Some(state), QuestionForm { state, ..form })
        }
    };
    if let Some(state) = settled {
        let receipt = Arc::new(receipt);
        until_recorded(move || {
            let (access, receipt) = (access.clone(), receipt.clone());
            async move { access.settle(&receipt, state).await }
        })
        .await?;
    }
    Ok(Answered::Form(current))
}

fn needs_question_proof(receipt: &QuestionReceipt, focused: bool) -> bool {
    receipt.state == QuestionState::Submitting
        || (focused && receipt.state == QuestionState::Closed && receipt.digest.is_some())
}

fn display_status(durable: QuestionState, live: Option<QuestionState>) -> QuestionState {
    match (durable, live) {
        (QuestionState::Submitting, Some(QuestionState::Closed)) => QuestionState::Closed,
        // Codex still shows the question waiting, so it takes a new answer; the closed one
        // keeps its own record, which a later proof may still make answered.
        (QuestionState::Closed, Some(QuestionState::Pending)) => QuestionState::Pending,
        (durable, _) => durable,
    }
}

fn project_titled(values: Vec<TitledQuestion>) -> Option<Vec<Question>> {
    if values.is_empty() || values.len() > MAX_QUESTIONS {
        return None;
    }
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            let options = value.options.unwrap_or_default();
            if !visible(&value.title, 8192, true) || options.len() > MAX_OPTIONS {
                return None;
            }
            let mut seen = HashSet::new();
            let options = options
                .into_iter()
                .map(|label| {
                    (visible(&label, 1024, false) && seen.insert(label.clone())).then_some(
                        QuestionOption {
                            label,
                            description: String::new(),
                            preview: None,
                        },
                    )
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Question {
                id: format!("question-{}", index + 1),
                header: String::new(),
                prompt: value.title,
                allows_other: true,
                secret: value.is_secret,
                multi_select: false,
                options,
            })
        })
        .collect()
}
