//! Questions an agent asks the user: their forms, the receipts of answers, and the store
//! of answer attempts.

use std::sync::atomic::AtomicBool;

use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::sessions::{QuestionMode, QuestionState};
use reviewq_protocol::ids::{
    InputId, ReceiptId, ReportHash, ResourceId, RunId, SessionKey, SubmissionId, TranscriptItemId,
    TurnId,
};
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::actor::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::providers::agents::capabilities::QuestionAnswers;
use crate::providers::agents::identity::AgentIdentity;
use crate::providers::agents::provider::{AgentProvider, AgentQuestions};
use crate::sessions::{MessageBody, Sessions};
use crate::transcripts::file::FileSource;
use crate::transcripts::navigation::item_reference;
use crate::transcripts::{Bookmark, SourceAnchor, TranscriptSession, session};
use crate::{Core, Error};
use answers::{check, emit, offset, receipt, replay, reserve};

pub(crate) use agent_questions::remember as remember_async;
pub use answers::{QuestionAnswer, Submission, answer_digest};

pub(in crate::sessions) mod agent_questions;
mod answers;
pub(crate) mod settling;

const FIELDS: &str = "request_id,agent_turn_id,agent_item_id,source_generation,source_position,
                     blocking,answer_digest,state,attempt_id";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub prompt: String,
    pub options: Vec<QuestionOption>,
    pub allows_other: bool,
    pub secret: bool,
    pub multi_select: bool,
}

impl From<&Question> for dto::Question {
    fn from(value: &Question) -> Self {
        Self {
            id: value.id.clone(),
            header: value.header.clone(),
            question: value.prompt.clone(),
            options: value
                .options
                .iter()
                .map(|option| dto::Choice {
                    label: option.label.clone(),
                    description: option.description.clone(),
                    preview: option.preview.clone(),
                })
                .collect(),
            is_other: value.allows_other,
            is_secret: value.secret,
            multi_select: value.multi_select,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    pub preview: Option<String>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct QuestionForm {
    pub request: String,
    pub turn: TurnId,
    pub item: InputId,
    pub blocking: bool,
    pub mode: QuestionMode,
    pub state: QuestionState,
    pub answered_elsewhere: bool,
    /// A `Submitting` answer whose carrier has not confirmed it by the moment the terminal is
    /// offered beside it.
    pub offers_terminal: bool,
    /// A `Submitting` answer that no longer holds the composer, though it waits for its end.
    pub frees_composer: bool,
    pub questions: Vec<Question>,
    pub locator: Option<SourceAnchor>,
}

#[derive(Clone)]
pub struct QuestionAccess {
    actor: Actor,
    session: TranscriptSession,
    core: Core,
}

impl QuestionAccess {
    pub fn new(actor: Actor, session: TranscriptSession, core: Core) -> Self {
        Self {
            actor,
            session,
            core,
        }
    }

    pub fn session(&self) -> &TranscriptSession {
        &self.session
    }

    /// Runs `read` on the session's transcript file in one of the read slots; `None` while the
    /// file cannot be found.
    pub async fn read_transcript<T: Send + 'static>(
        &self,
        read: impl FnOnce(FileSource, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> Result<Option<T>, Error> {
        self.core
            .transcripts()
            .files()
            .inspect(self.session.clone(), read)
            .await
    }

    pub async fn attempts(&self, request: Option<String>) -> Result<Vec<QuestionReceipt>, Error> {
        self.core
            .sessions()
            .question_attempts(self.actor.clone(), self.session.clone(), request)
            .await
    }

    pub async fn settle(
        &self,
        receipt: &QuestionReceipt,
        state: QuestionState,
    ) -> Result<(), Error> {
        self.core
            .sessions()
            .settle_question(
                self.actor.clone(),
                self.session.clone(),
                receipt.key.clone(),
                receipt.attempt_id.clone(),
                state,
            )
            .await
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestionAnchor {
    pub generation: String,
    pub opening: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestionKey {
    pub request: String,
    pub turn: TurnId,
    pub item: InputId,
    pub anchor: QuestionAnchor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedAgentQuestion {
    pub key: QuestionKey,
    pub line_sha256: ReportHash,
    pub occurred_at_ms: i64,
    pub state: QuestionState,
}

impl ObservedAgentQuestion {
    /// An addressable state projection when its body cannot be recovered.
    pub fn form(&self, state: QuestionState) -> QuestionForm {
        QuestionForm {
            request: self.key.request.clone(),
            turn: self.key.turn.clone(),
            item: self.key.item.clone(),
            blocking: false,
            mode: QuestionMode::Async,
            state,
            answered_elsewhere: false,
            offers_terminal: false,
            frees_composer: false,
            questions: Vec::new(),
            locator: None,
        }
    }

    /// Its state while its file has not proven it: a pending question shows as unavailable.
    pub fn unverified_state(&self) -> QuestionState {
        if self.state == QuestionState::Pending {
            QuestionState::Unavailable
        } else {
            self.state
        }
    }

    /// Its form while its file has not proven it.
    pub fn unverified(&self) -> QuestionForm {
        self.form(self.unverified_state())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AsyncQuestionDispatch {
    pub session: TranscriptSession,
    pub question: ObservedAgentQuestion,
}

#[derive(Clone)]
pub struct QuestionReceipt {
    pub attempt_id: ReceiptId,
    pub key: QuestionKey,
    pub blocking: bool,
    pub state: QuestionState,
    /// Secret responses have no durable payload or content digest.
    pub digest: Option<[u8; 32]>,
}

impl QuestionReceipt {
    pub fn matches(&self, form: &QuestionForm) -> bool {
        self.key.request == form.request && self.key.turn == form.turn && self.key.item == form.item
    }

    pub fn form(&self) -> QuestionForm {
        QuestionForm {
            request: self.key.request.clone(),
            turn: self.key.turn.clone(),
            item: self.key.item.clone(),
            blocking: self.blocking,
            mode: QuestionMode::Agent,
            state: self.state,
            answered_elsewhere: false,
            // A stored answer that no live carrier holds has none to confirm it.
            offers_terminal: self.state == QuestionState::Submitting,
            frees_composer: false,
            questions: Vec::new(),
            locator: None,
        }
    }
}

pub enum QuestionAdmission {
    Reserved(QuestionReceipt),
    Existing(QuestionReceipt),
}

impl Sessions<'_> {
    /// Whether the agent of `session` keeps its questions for ReviewQ to answer later.
    fn answers_later(&self, session: &TranscriptSession) -> Result<bool, Error> {
        let agent = self
            .core
            .providers()?
            .agents()
            .get(session.binding.identity().provider())?;
        Ok(agent.descriptor().capabilities.question_answers == QuestionAnswers::Pending)
    }

    /// The question forms of the session `session` of `run`, from `request` when the caller
    /// names one: the agent's own when it can serve them here, else the answer attempts of an
    /// agent that keeps its requests, which also shows the questions its transcript holds.
    pub async fn questions(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        request: Option<String>,
    ) -> Result<Snapshot<dto::Forms>, Error> {
        validate_request(request.as_deref())?;
        let stored = self
            .core
            .transcripts()
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let identity = stored.value.binding.identity();
        let agent = &self
            .core
            .providers()?
            .agents()
            .get(identity.provider())?
            .provider;
        let pending = keeps_requests(agent.as_ref());
        let host = served(agent.as_ref(), identity);
        let mut forms = match host {
            Some(host) => {
                host.questions(
                    QuestionAccess::new(actor.clone(), stored.value.clone(), self.core.clone()),
                    request.clone(),
                )
                .await?
            }
            None if pending => self
                .question_attempts(actor.clone(), stored.value.clone(), request.clone())
                .await?
                .into_iter()
                .map(|receipt| receipt.form())
                .collect(),
            None => Vec::new(),
        };
        if pending {
            let known = self
                .observed_agent_questions(actor.clone(), stored.value.clone(), request.clone())
                .await?;
            let observed = match self
                .core
                .transcripts()
                .files()
                .agent_questions(stored.value.clone(), known, request.clone())
                .await
            {
                Ok(observed) => observed,
                Err(_) if !forms.is_empty() => Vec::new(),
                Err(error) => return Err(error),
            };
            for form in observed {
                if let Some(prior) = forms.iter_mut().find(|prior| prior.request == form.request) {
                    *prior = form;
                } else {
                    forms.push(form);
                }
            }
            forms.sort_by_key(|form| {
                !matches!(
                    form.state,
                    QuestionState::Pending | QuestionState::Submitting
                )
            });
            forms.truncate(8);
        }
        let local_operator = matches!(actor.scope(), ActorScope::LocalOperator);
        let can_answer = self.core.sends_allowed() && host.is_some() && (pending || local_operator);
        if self
            .core
            .transcripts()
            .session(actor, run.clone(), session.clone())
            .await?
            .value
            != stored.value
        {
            return Err(Error::StaleRevision);
        }
        let available = host.is_some() || !forms.is_empty();
        if available && request.is_some() && forms.is_empty() {
            return Err(Error::NotFound);
        }
        let items = forms
            .into_iter()
            .map(|form| project(self.core, &run, &session, form, can_answer, local_operator))
            .collect::<Result<_, _>>()?;
        Ok(Snapshot {
            value: dto::Forms {
                run_id: run,
                session_key: session,
                available,
                items,
            },
            cursor: stored.cursor,
        })
    }

    pub(crate) async fn current_session(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> Result<TranscriptSession, Error> {
        self.core
            .store()
            .read(move |db| session::load(db, &actor, run, session))
            .await
    }

    async fn observed_agent_questions(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> Result<Vec<ObservedAgentQuestion>, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session, answers_later)?;
                agent_questions::list(db, &session, request.as_deref(), false)
            })
            .await
    }

    async fn admit_agent_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        question: ObservedAgentQuestion,
        body: MessageBody,
        digest: [u8; 32],
    ) -> Result<QuestionState, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .write(move |tx| {
                check(tx, &actor, &session, answers_later)?;
                agent_questions::admit(tx, actor, session, submission, question, body, digest)
            })
            .await
    }

    async fn replay_agent_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        request: String,
        digest: [u8; 32],
    ) -> Result<Option<QuestionState>, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session, answers_later)?;
                let digest = agent_questions::request_digest(&session.target, &request, digest);
                agent_questions::replay(db, &actor, &session.target, &submission, &request, &digest)
            })
            .await
    }

    pub async fn question_attempts(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> Result<Vec<QuestionReceipt>, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session, answers_later)?;
                let (address, count) = if request.is_some() {
                    (" AND request_id=?2", 2)
                } else {
                    ("", 1)
                };
                let mut read = db.prepare_cached(&format!(
                    "SELECT {FIELDS} FROM question_attempts WHERE attempt_id IN (
                         SELECT attempt_id FROM question_receipt_heads WHERE session_key=?1{address}
                     ) ORDER BY updated_at_ms DESC, request_id LIMIT 8"
                ))?;
                let values = [
                    Some(session.target.session_key().as_str()),
                    request.as_deref(),
                ];
                let mut rows = read.query(rusqlite::params_from_iter(values[..count].iter()))?;
                let mut receipts = Vec::new();
                while let Some(row) = rows.next()? {
                    receipts.push(receipt(row)?);
                }
                Ok(receipts)
            })
            .await
    }

    pub(crate) async fn replay_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: String,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> Result<Option<QuestionReceipt>, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session, answers_later)?;
                replay(db, &actor, &session, &request, &submission, Some(digest))
            })
            .await
    }

    pub(crate) async fn reserve_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        receipt: QuestionReceipt,
    ) -> Result<QuestionAdmission, Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store()
            .write(move |tx| reserve(tx, actor, session, submission, receipt, answers_later))
            .await
    }

    pub(crate) async fn settle_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        key: QuestionKey,
        attempt_id: ReceiptId,
        state: QuestionState,
    ) -> Result<(), Error> {
        let answers_later = self.answers_later(&session)?;
        self.core
            .store().write(move |tx| {
                check(tx, &actor, &session, answers_later)?;
                let state = match state {
                    QuestionState::Answered => "answered",
                    QuestionState::Closed => "closed",
                    QuestionState::Unavailable => "unavailable",
                    _ => return Err(Error::InvalidRequest),
                };
                let changed = tx.execute(
                    "UPDATE question_attempts SET state=?7,updated_at_ms=?8
                     WHERE session_key=?1 AND request_id=?2 AND agent_turn_id=?3 AND agent_item_id=?4
                       AND source_generation=?5 AND source_position=?6 AND state!=?7 AND attempt_id=?9
                       AND ((?7='answered' AND answer_digest IS NOT NULL AND state IN ('submitting','closed'))
                           OR (?7 IN ('closed','unavailable') AND state='submitting'))",
                    params![session.target.session_key().as_str(),key.request,key.turn.as_str(),
                        key.item.as_str(),key.anchor.generation,offset(key.anchor.opening)?,state,unix_millis().ok_or(Error::Internal)?,attempt_id.as_str()],
                )?;
                if changed != 0 {
                    emit(tx, &session)?;
                }
                Ok(())
            }).await
    }
}

pub(crate) fn active_async(
    db: &Connection,
    session: &TranscriptSession,
) -> Result<Vec<ObservedAgentQuestion>, Error> {
    agent_questions::list(db, session, None, true)
}

/// The stable ID of one question an agent asked, from its conversation, turn and item.
pub fn request_id(thread: &str, turn: &str, item: &str) -> String {
    let mut digest = Sha256::new();
    for field in [thread, turn, item] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    ReportHash::from_sha256(digest.finalize().into()).to_string()
}

/// Whether `text` is nonempty, at most `limit` bytes, and free of control characters other
/// than line breaks and tabs when `multiline`.
pub fn visible(text: &str, limit: usize, multiline: bool) -> bool {
    !text.is_empty()
        && text.len() <= limit
        && !text
            .chars()
            .any(|ch| ch.is_control() && !(multiline && matches!(ch, '\n' | '\r' | '\t')))
}

/// The agent's questions part when it can serve the questions of `identity`'s session here:
/// it is set up and supports the session.
fn served<'a>(
    agent: &'a dyn AgentProvider,
    identity: &AgentIdentity,
) -> Option<&'a dyn AgentQuestions> {
    let questions = agent.questions();
    (agent.present() && questions.supports_questions(identity)).then_some(questions)
}

/// Whether the agent keeps a question's request, so that ReviewQ answers it later and lists
/// it from its own attempts and the transcript.
fn keeps_requests(agent: &dyn AgentProvider) -> bool {
    agent.descriptor().capabilities.question_answers == QuestionAnswers::Pending
}

/// A question form as the routes and the agent tools reply with it. `can_answer` when sends
/// are allowed and the session's agent can answer it here.
fn project(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    value: QuestionForm,
    can_answer: bool,
    local_operator: bool,
) -> Result<dto::Form, Error> {
    let locator = value
        .locator
        .map(|locator| {
            item_reference(
                core,
                run,
                session,
                &locator.generation,
                &value.item,
                &Bookmark::File(locator.file),
                Some(&value.turn),
            )
        })
        .transpose()?;
    Ok(dto::Form {
        run_id: run.clone(),
        session_key: session.clone(),
        request_id: ResourceId::new(&value.request).map_err(|_| Error::Internal)?,
        turn_id: value.turn.clone(),
        item_id: TranscriptItemId::new(value.item.as_str()).map_err(|_| Error::Internal)?,
        blocking: value.blocking,
        mode: value.mode,
        answerable: can_answer
            && value.state == QuestionState::Pending
            && !value.questions.is_empty()
            && (!value.questions.iter().any(|question| question.secret)
                || (value.mode == QuestionMode::Agent && value.blocking && local_operator)),
        answered_elsewhere: value.answered_elsewhere,
        offers_terminal: value.offers_terminal,
        frees_composer: value.frees_composer,
        status: value.state,
        questions: value.questions.iter().map(dto::Question::from).collect(),
        locator,
    })
}

/// A named question request is one ID's text.
fn validate_request(request: Option<&str>) -> Result<(), Error> {
    if request.is_some_and(|value| ResourceId::new(value).is_err()) {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}
