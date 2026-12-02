use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::ids::{
    InputId, ReceiptId, ReportHash, RunId, SessionKey, SubmissionId, TurnId,
};
use sha2::{Digest, Sha256};

use super::MessageBody;
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::providers::agents::identity::AgentIdentity;
use crate::transcripts::{SourceAnchor, TranscriptSession};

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
    pub state: QuestionStatus,
    pub answered_elsewhere: bool,
    pub questions: Vec<Question>,
    pub locator: Option<SourceAnchor>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum QuestionMode {
    Native,
    Async,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionStatus {
    Pending,
    Submitting,
    Answered,
    Closed,
    Unavailable,
    Uncertain,
}

impl QuestionStatus {
    pub fn can_settle(self) -> bool {
        matches!(self, Self::Submitting | Self::Uncertain)
    }
}

#[derive(Clone)]
pub struct QuestionAccess {
    actor: Actor,
    session: TranscriptSession,
    store: Arc<dyn QuestionStore>,
}

impl QuestionAccess {
    pub fn new(actor: Actor, session: TranscriptSession, store: Arc<dyn QuestionStore>) -> Self {
        Self {
            actor,
            session,
            store,
        }
    }

    pub fn session(&self) -> &TranscriptSession {
        &self.session
    }

    pub async fn attempts(&self, request: Option<String>) -> Result<Vec<QuestionReceipt>, Error> {
        self.store
            .question_attempts(self.actor.clone(), self.session.clone(), request)
            .await
    }

    pub async fn settle(
        &self,
        receipt: &QuestionReceipt,
        state: QuestionStatus,
    ) -> Result<(), Error> {
        self.store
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
pub struct ObservedAsyncQuestion {
    pub key: QuestionKey,
    pub line_sha256: ReportHash,
    pub occurred_at_ms: i64,
    pub state: QuestionStatus,
}

impl ObservedAsyncQuestion {
    /// An addressable state projection when its body cannot be recovered.
    pub fn form(&self, state: QuestionStatus) -> QuestionForm {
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
    pub question: ObservedAsyncQuestion,
}

pub struct QuestionReceipt {
    pub attempt_id: ReceiptId,
    pub key: QuestionKey,
    pub blocking: bool,
    pub state: QuestionStatus,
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
            mode: QuestionMode::Native,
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

pub trait QuestionStore: Send + Sync {
    /// The session's transcript identity as `actor` may read it now.
    fn current_session(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<TranscriptSession, Error>>;

    fn observed_async_questions(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<ObservedAsyncQuestion>, Error>>;

    fn admit_async_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        question: ObservedAsyncQuestion,
        body: MessageBody,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<QuestionStatus, Error>>;

    fn replay_async_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        request: String,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<Option<QuestionStatus>, Error>>;

    fn question_attempts(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionReceipt>, Error>>;

    fn replay_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: String,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<Option<QuestionReceipt>, Error>>;

    fn reserve_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        receipt: QuestionReceipt,
    ) -> BoxFuture<'_, Result<QuestionAdmission, Error>>;

    fn settle_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        key: QuestionKey,
        attempt_id: ReceiptId,
        state: QuestionStatus,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub struct QuestionAnswer {
    pub request: String,
    pub submission: SubmissionId,
    pub answers: BTreeMap<String, Vec<String>>,
    pub access: QuestionAccess,
    address: Option<(TurnId, InputId)>,
}

impl QuestionAnswer {
    pub fn new(
        request: String,
        submission: SubmissionId,
        answers: BTreeMap<String, Vec<String>>,
        access: QuestionAccess,
        address: Option<(TurnId, InputId)>,
    ) -> Self {
        Self {
            request,
            submission,
            answers,
            access,
            address,
        }
    }

    /// Native reply channels require a captured browser turn and item address.
    pub fn require_address(&self) -> Result<(), Error> {
        self.address
            .as_ref()
            .map(|_| ())
            .ok_or(Error::InvalidRequest)
    }

    pub fn check_address(&self, request: &str, turn: &TurnId, item: &InputId) -> Result<(), Error> {
        if self.request != request
            || self
                .address
                .as_ref()
                .is_some_and(|(expected_turn, expected_item)| {
                    expected_turn != turn || expected_item != item
                })
        {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }

    pub fn identity(&self) -> &AgentIdentity {
        self.access.session.binding.identity()
    }

    pub fn session(&self) -> &TranscriptSession {
        &self.access.session
    }

    pub fn allows_secret(&self) -> bool {
        matches!(self.access.actor.scope(), ActorScope::LocalOperator)
    }

    pub fn digest(&self) -> Result<[u8; 32], Error> {
        answer_digest(&self.answers)
    }

    pub fn async_body(&self, form: &QuestionForm) -> Result<MessageBody, Error> {
        use std::fmt::Write as _;

        if form.mode != QuestionMode::Async || self.validate(form)? {
            return Err(Error::InvalidRequest);
        }
        let mut text = format!("Answer to Codex question ({}:{}):", form.turn, form.item);
        for question in &form.questions {
            write!(
                text,
                "\n\n{}: {}",
                question.id, self.answers[&question.id][0]
            )
            .map_err(|_| Error::Internal)?;
        }
        MessageBody::new(&text)
    }

    pub fn validate(&self, form: &QuestionForm) -> Result<bool, Error> {
        self.check_address(&form.request, &form.turn, &form.item)?;
        let secret = form.questions.iter().any(|question| question.secret);
        if (secret && (!form.blocking || !self.allows_secret()))
            || self.answers.len() != form.questions.len()
        {
            return Err(Error::InvalidRequest);
        }
        for question in &form.questions {
            let Some(values) = self.answers.get(&question.id) else {
                return Err(Error::InvalidRequest);
            };
            if values.is_empty()
                || values.len()
                    > if question.multi_select {
                        question.options.len().max(1)
                    } else {
                        1
                    }
                || values.iter().enumerate().any(|(index, value)| {
                    value.is_empty()
                        || value.len() > 8192
                        || value
                            .chars()
                            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                        || values[..index].contains(value)
                        || ((values.len() > 1
                            || (!question.allows_other && !question.options.is_empty()))
                            && !question.options.iter().any(|option| &option.label == value))
                })
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(secret)
    }

    pub async fn replay(&self, digest: [u8; 32]) -> Result<Option<QuestionReceipt>, Error> {
        self.access
            .store
            .replay_question(
                self.access.actor.clone(),
                self.access.session.clone(),
                self.request.clone(),
                self.submission.clone(),
                digest,
            )
            .await
    }

    pub async fn reserve(&self, receipt: QuestionReceipt) -> Result<QuestionAdmission, Error> {
        self.access
            .store
            .reserve_question(
                self.access.actor.clone(),
                self.access.session.clone(),
                self.submission.clone(),
                receipt,
            )
            .await
    }

    pub async fn check(&self) -> Result<(), Error> {
        let current = self
            .access
            .store
            .current_session(
                self.access.actor.clone(),
                self.access.session.target.run_id().clone(),
                self.access.session.target.session_key().clone(),
            )
            .await?;
        if current != self.access.session {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// Canonical comparison shared by admission and exact native result observation.
pub fn answer_digest(answers: &BTreeMap<String, Vec<String>>) -> Result<[u8; 32], Error> {
    if answers.len() > 16 {
        return Err(Error::InvalidRequest);
    }
    let mut total = 0;
    let mut digest = Sha256::new();
    for (id, values) in answers {
        let [value] = values.as_slice() else {
            return Err(Error::InvalidRequest);
        };
        if id.len() > 256 || value.len() > 8_192 {
            return Err(Error::InvalidRequest);
        }
        total += id.len() + value.len();
        for field in [id, value] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
    }
    if total > 48 * 1024 {
        return Err(Error::PayloadTooLarge);
    }
    Ok(digest.finalize().into())
}
