//! Questions an agent asks the user: their forms, the receipts of answers, and the store
//! of answer attempts.

use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::sessions::{QuestionMode, QuestionState};
use reviewq_protocol::ids::{
    InputId, ReceiptId, ReportHash, ResourceId, RunId, SessionKey, SubmissionId, TranscriptItemId,
    TurnId,
};
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::actor::Actor;
use crate::sessions::{MessageBody, Sessions};
use crate::transcripts::navigation::item_reference;
use crate::transcripts::{Bookmark, SourceAnchor, TranscriptSession, session};
use crate::{Core, Error};
use answers::{check, emit, offset, receipt, replay, reserve};

pub(crate) use agent_questions::remember as remember_async;
pub use answers::{QuestionAnswer, answer_digest};

pub(in crate::sessions) mod agent_questions;
mod answers;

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
            questions: Vec::new(),
            locator: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AsyncQuestionDispatch {
    pub session: TranscriptSession,
    pub question: ObservedAgentQuestion,
}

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

    pub async fn observed_agent_questions(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> Result<Vec<ObservedAgentQuestion>, Error> {
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session)?;
                agent_questions::list(db, &session, request.as_deref(), false)
            })
            .await
    }

    pub async fn admit_agent_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        question: ObservedAgentQuestion,
        body: MessageBody,
        digest: [u8; 32],
    ) -> Result<QuestionState, Error> {
        self.core
            .store()
            .write(move |tx| {
                agent_questions::admit(tx, actor, session, submission, question, body, digest)
            })
            .await
    }

    pub async fn replay_agent_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        request: String,
        digest: [u8; 32],
    ) -> Result<Option<QuestionState>, Error> {
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session)?;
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
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session)?;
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
        self.core
            .store()
            .read(move |db| {
                check(db, &actor, &session)?;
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
        self.core
            .store()
            .write(move |tx| reserve(tx, actor, session, submission, receipt))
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
        self.core
            .store().write(move |tx| {
                check(tx, &actor, &session)?;
                let state = match state {
                    QuestionState::Answered => "answered",
                    QuestionState::Closed => "closed",
                    QuestionState::Uncertain => "uncertain",
                    QuestionState::Unavailable => "unavailable",
                    _ => return Err(Error::InvalidRequest),
                };
                let changed = tx.execute(
                    "UPDATE question_attempts SET state=?7,updated_at_ms=?8
                     WHERE session_key=?1 AND request_id=?2 AND agent_turn_id=?3 AND agent_item_id=?4
                       AND source_generation=?5 AND source_position=?6 AND state!=?7 AND attempt_id=?9
                       AND ((?7='answered' AND answer_digest IS NOT NULL AND state IN ('submitting','closed','uncertain'))
                           OR (?7='closed' AND state IN ('submitting','uncertain'))
                           OR (?7 IN ('uncertain','unavailable') AND state='submitting'))",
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

/// A question form as the routes and the agent tools reply with it. `can_answer` when sends
/// are allowed and the session's agent can answer it here.
pub fn project(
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
        status: value.state,
        questions: value.questions.iter().map(dto::Question::from).collect(),
        locator,
    })
}

/// A named question request is one ID's text.
pub fn validate_request(request: Option<&str>) -> Result<(), Error> {
    if request.is_some_and(|value| ResourceId::new(value).is_err()) {
        return Err(Error::InvalidRequest);
    }
    Ok(())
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
