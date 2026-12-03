//! The questions Codex asks, as its transcript and its connection write them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::AgentQuestions;
use reviewq_core::retry::until_recorded;
use reviewq_core::sessions::{
    Question, QuestionAccess, QuestionAdmission, QuestionAnswer, QuestionForm, QuestionKey,
    QuestionOption, QuestionReceipt,
};
use reviewq_core::sessions::{request_id, visible};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::QuestionMode;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::tools::deadlines::LONG;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Codex;
use super::connection::AnswerError;
use super::session::{Thread, ThreadState, TurnState, canonical_cwd};
use super::transcript::{self, proof};

use crate::providers::codex::descriptor::DESCRIPTOR;

const MAX_QUESTIONS: usize = 16;
const MAX_OPTIONS: usize = 32;
pub(crate) const ASYNC_FORM_BYTES: u64 = 48 * 1024;
pub(crate) const QUESTION_TOOL: &str = "request_user_input";
const MAX_FORMS: usize = 64;
const MAX_RESULT_SECONDS: u64 = 8;
const FRAME_BUDGET: usize = 48 * 1024;
const CACHE_LIFETIME: Duration = Duration::from_secs(30 * 60);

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

#[derive(Default)]
pub(super) struct Questions(HashMap<String, Live>);

impl Questions {
    pub(super) fn pending_threads(&mut self) -> Vec<AgentSessionId> {
        self.prune();
        let mut threads: Vec<_> = self
            .0
            .values()
            .filter(|live| {
                matches!(
                    live.form.state,
                    QuestionState::Pending | QuestionState::Submitting | QuestionState::Uncertain
                )
            })
            .filter_map(|live| live.thread.parse().ok())
            .collect();
        threads.sort_unstable();
        threads.dedup();
        threads
    }

    pub(super) fn frames(&mut self, frame: &Value) {
        match frame.get("method").and_then(Value::as_str) {
            Some("item/tool/requestUserInput") => {
                if let Some(id) = frame.get("id").filter(|id| valid_server_request_id(id))
                    && let Some(params) = frame.get("params")
                    && let Ok(encoded) = serde_json::to_vec(params)
                    && encoded.len() <= FRAME_BUDGET
                    && let Ok(input) = serde_json::from_slice::<UserInputRequest>(&encoded)
                {
                    self.insert(id.clone(), input);
                }
            }
            Some("serverRequest/resolved") => {
                let Some(thread) = frame.pointer("/params/threadId").and_then(Value::as_str) else {
                    return;
                };
                let Some(id) = frame.pointer("/params/requestId") else {
                    return;
                };
                for live in self
                    .0
                    .values_mut()
                    .filter(|live| live.thread == thread && &live.server_request_id == id)
                {
                    live.form.state = match live.form.state {
                        QuestionState::Pending
                        | QuestionState::Submitting
                        | QuestionState::Uncertain => QuestionState::Closed,
                        existing => existing,
                    };
                }
            }
            Some("turn/completed") => {
                let Some(thread) = frame.pointer("/params/threadId").and_then(Value::as_str) else {
                    return;
                };
                let Some(turn) = frame.pointer("/params/turn/id").and_then(Value::as_str) else {
                    return;
                };
                for live in self
                    .0
                    .values_mut()
                    .filter(|live| live.thread == thread && live.form.turn.as_str() == turn)
                {
                    if live.form.state == QuestionState::Pending {
                        live.form.state = QuestionState::Closed;
                    }
                }
            }
            _ => {}
        }
    }

    fn insert(&mut self, server_request_id: Value, input: UserInputRequest) {
        self.prune();
        if self.0.len() >= MAX_FORMS
            || !visible(&input.thread_id, 256, false)
            || self.0.values().any(|live| {
                live.thread == input.thread_id
                    && live.server_request_id == server_request_id
                    && (live.form.state != QuestionState::Unavailable || live.submission.is_some())
            })
        {
            return;
        }
        let (Ok(turn), Ok(item)) = (input.turn_id.parse(), input.item_id.parse()) else {
            return;
        };
        let Some(questions) = project_questions(input.questions) else {
            return;
        };
        let request = request_id(&input.thread_id, &input.turn_id, &input.item_id);
        if self.0.get(&request).is_some_and(|prior| {
            prior.form.state != QuestionState::Unavailable || prior.submission.is_some()
        }) {
            return;
        }
        self.0.insert(
            request.clone(),
            Live {
                thread: input.thread_id,
                server_request_id,
                seen: Instant::now(),
                submission: None,
                form: QuestionForm {
                    request,
                    turn,
                    item,
                    blocking: input.is_blocking,
                    mode: QuestionMode::Agent,
                    answered_elsewhere: false,
                    state: QuestionState::Pending,
                    questions,
                    locator: None,
                },
            },
        );
    }

    pub(super) fn list(&mut self, thread: &str, request: Option<&str>) -> Vec<QuestionForm> {
        self.prune();
        let mut results: Vec<_> = self
            .0
            .values()
            .filter(|live| {
                live.thread == thread && request.is_none_or(|request| live.form.request == request)
            })
            .collect();
        results.sort_unstable_by_key(|live| {
            (
                !matches!(
                    live.form.state,
                    QuestionState::Pending | QuestionState::Submitting
                ),
                std::cmp::Reverse(live.seen),
            )
        });
        results
            .into_iter()
            .take(8)
            .map(|live| live.form.clone())
            .collect()
    }

    pub(super) fn prepare(
        &mut self,
        answer: QuestionAnswer,
        expected: QuestionForm,
    ) -> Result<(QuestionForm, Option<Value>), Error> {
        self.prune();
        let live = self
            .0
            .get_mut(&answer.request)
            .filter(|live| live.thread == answer.identity().agent_session_id().as_str())
            .ok_or(Error::NotFound)?;
        if live.form.state != QuestionState::Pending {
            return Ok((live.form.clone(), None));
        }
        if live.form != expected || live.submission.is_some() {
            return Err(Error::Conflict);
        }
        answer.validate(&live.form)?;
        live.submission = Some(Submission {
            expires: Instant::now() + Duration::from_secs(MAX_RESULT_SECONDS),
        });
        live.form.state = QuestionState::Submitting;
        let answers = answer
            .answers
            .into_iter()
            .map(|(id, values)| (id, json!({"answers":values})))
            .collect::<serde_json::Map<_, _>>();
        Ok((
            live.form.clone(),
            Some(json!({"id":live.server_request_id, "result":{"answers":answers}})),
        ))
    }

    pub(super) fn disconnect(&mut self) {
        for live in self.0.values_mut() {
            live.form.state = match live.form.state {
                QuestionState::Pending => QuestionState::Unavailable,
                QuestionState::Submitting => QuestionState::Uncertain,
                existing => existing,
            };
        }
    }

    pub(super) fn next(&mut self) -> (bool, Option<tokio::time::Instant>) {
        self.prune();
        let expiration = self
            .0
            .values()
            .filter_map(|live| match live.form.state {
                QuestionState::Pending => Some(live.seen + CACHE_LIFETIME),
                QuestionState::Submitting => live.submission.as_ref().map(|value| value.expires),
                _ => None,
            })
            .min()
            .map(tokio::time::Instant::from_std);
        (expiration.is_some(), expiration)
    }

    fn prune(&mut self) {
        let now = Instant::now();
        self.0.retain(|_, live| now - live.seen <= CACHE_LIFETIME);
        for live in self.0.values_mut() {
            if live.form.state == QuestionState::Submitting
                && live
                    .submission
                    .as_ref()
                    .is_some_and(|value| value.expires <= now)
            {
                live.form.state = QuestionState::Uncertain;
            }
        }
    }
}

struct Live {
    thread: String,
    server_request_id: Value,
    form: QuestionForm,
    seen: Instant,
    submission: Option<Submission>,
}

struct Submission {
    expires: Instant,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserInputRequest {
    thread_id: String,
    turn_id: String,
    item_id: String,
    is_blocking: bool,
    questions: Vec<ToolQuestion>,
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
            // An earlier answer left uncertain may have arrived although Codex still shows the
            // question waiting. Its transcript proof runs first, so one that arrived is
            // recorded answered, and the store then refuses to reserve this one.
            for mut earlier in answer.access.attempts(Some(form.request.clone())).await? {
                if earlier.state == QuestionState::Uncertain && earlier.matches(&form) {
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
        Err(failure) => {
            let state = match failure {
                AnswerError::BeforeSend => QuestionState::Unavailable,
                AnswerError::Uncertain => QuestionState::Uncertain,
            };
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
    receipt.state.can_settle()
        || (focused && receipt.state == QuestionState::Closed && receipt.digest.is_some())
}

fn display_status(durable: QuestionState, live: Option<QuestionState>) -> QuestionState {
    match (durable, live) {
        (QuestionState::Submitting, Some(QuestionState::Submitting)) => QuestionState::Submitting,
        (QuestionState::Submitting | QuestionState::Uncertain, Some(QuestionState::Closed)) => {
            QuestionState::Closed
        }
        (QuestionState::Submitting, _) => QuestionState::Uncertain,
        // Codex still shows the question waiting, so it takes a new answer; the uncertain one
        // keeps its own record until its transcript proof settles it.
        (QuestionState::Uncertain, Some(QuestionState::Pending)) => QuestionState::Pending,
        (durable, _) => durable,
    }
}

fn valid_server_request_id(value: &Value) -> bool {
    value.as_i64().is_some() || value.as_str().is_some_and(|id| visible(id, 256, false))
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
