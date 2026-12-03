//! Answers to an agent's questions: the answer itself, its digest, and the reserved and
//! replayed answer attempts.

use std::collections::BTreeMap;

use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::sessions::{QuestionMode, QuestionState};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{InputId, RunId, SessionKey, SubmissionId, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, Row, params};
use sha2::{Digest, Sha256};

use super::{
    FIELDS, ObservedAgentQuestion, QuestionAccess, QuestionAdmission, QuestionAnchor, QuestionForm,
    QuestionKey, QuestionReceipt, keeps_requests, project, served, validate_request,
};
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::providers::agents::identity::AgentIdentity;
use crate::rows::{parse, text};
use crate::sessions::{MessageBody, Sessions};
use crate::transcripts::{TranscriptSession, session};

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

    /// The agent's own reply channels require a captured browser turn and item address.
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

    /// The message that answers `form`, a question its agent keeps for a later answer.
    pub fn agent_question_body(&self, form: &QuestionForm) -> Result<MessageBody, Error> {
        use std::fmt::Write as _;

        if form.mode != QuestionMode::Async || self.validate(form)? {
            return Err(Error::InvalidRequest);
        }
        let agent = self
            .access
            .core
            .providers()?
            .agents()
            .get(self.identity().provider())?
            .descriptor();
        let mut text = format!(
            "Answer to {} question ({}:{}):",
            agent.short_name, form.turn, form.item
        );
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
            .core
            .sessions()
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
            .core
            .sessions()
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
            .core
            .sessions()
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

/// An answer to one question request as a route or an agent tool received it.
pub struct Submission {
    pub request: String,
    pub id: SubmissionId,
    pub answers: BTreeMap<String, dto::Values>,
    /// The turn and item the browser showed the question in; an agent tool names none.
    pub address: Option<(TurnId, InputId)>,
}

impl Sessions<'_> {
    /// Answers a question of the session `session` of `run`: a question its transcript showed
    /// by a message to the session, any other through the agent. `Forbidden` unless sends are
    /// allowed; an agent that holds its requests open takes answers only from the local
    /// operator at the browser's address.
    pub async fn answer_question(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        input: Submission,
    ) -> Result<Snapshot<dto::Form>, Error> {
        if !self.core.sends_allowed() {
            return Err(Error::Forbidden);
        }
        validate_request(Some(&input.request))?;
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
        let known = if keeps_requests(agent.as_ref()) {
            self.observed_agent_questions(
                actor.clone(),
                stored.value.clone(),
                Some(input.request.clone()),
            )
            .await?
            .pop()
        } else {
            if input.address.is_none() || !matches!(actor.scope(), ActorScope::LocalOperator) {
                return Err(Error::Forbidden);
            }
            None
        };
        let host = served(agent.as_ref(), identity).ok_or(Error::Unavailable)?;
        let answers = input
            .answers
            .into_iter()
            .map(|(id, value)| (id, value.answers))
            .collect();
        let local_operator = matches!(actor.scope(), ActorScope::LocalOperator);
        let answer = QuestionAnswer::new(
            input.request,
            input.id,
            answers,
            QuestionAccess::new(actor.clone(), stored.value, self.core.clone()),
            input.address,
        );
        let form = match known {
            Some(evidence) => self.answer_by_message(actor, answer, evidence).await?,
            None => host.answer_question(answer).await?,
        };
        Ok(Snapshot {
            value: project(self.core, &run, &session, form, true, local_operator)?,
            cursor: stored.cursor,
        })
    }

    /// Answers the question `evidence` the transcript showed with a message to the session,
    /// after the file proves it still pending; a repeated submission answers its first state.
    async fn answer_by_message(
        &self,
        actor: Actor,
        answer: QuestionAnswer,
        evidence: ObservedAgentQuestion,
    ) -> Result<QuestionForm, Error> {
        let files = self.core.transcripts().files();
        answer.check_address(
            &evidence.key.request,
            &evidence.key.turn,
            &evidence.key.item,
        )?;
        let digest = answer.digest()?;
        let session = answer.session().clone();
        if let Some(state) = self
            .replay_agent_answer(
                actor.clone(),
                session.clone(),
                answer.submission.clone(),
                answer.request.clone(),
                digest,
            )
            .await?
        {
            let bare = evidence.form(state);
            let form = files
                .agent_questions(session, vec![evidence], Some(answer.request))
                .await
                .ok()
                .and_then(|mut forms| forms.pop())
                .unwrap_or(bare);
            return Ok(QuestionForm { state, ..form });
        }
        let mut form = files
            .prove_agent_question(session.clone(), evidence.clone())
            .await?
            .ok_or(Error::Unavailable)?;
        if form.state != QuestionState::Pending {
            return Err(Error::PreconditionFailed);
        }
        let body = answer.agent_question_body(&form)?;
        form.state = self
            .admit_agent_answer(actor, session, answer.submission, evidence, body, digest)
            .await?;
        Ok(form)
    }
}

/// Canonical comparison shared by admission and the exact observation of the agent's result.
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

/// Refuses a session that changed since `session` was read, or whose agent does not keep its
/// questions for ReviewQ to answer later, as `answers_later` says.
pub(super) fn check(
    db: &Connection,
    actor: &Actor,
    session: &TranscriptSession,
    answers_later: bool,
) -> Result<(), Error> {
    let current = session::load(
        db,
        actor,
        session.target.run_id().clone(),
        session.target.session_key().clone(),
    )?;
    if current != *session || !answers_later {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) fn reserve(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    session: TranscriptSession,
    submission: SubmissionId,
    receipt: QuestionReceipt,
    answers_later: bool,
) -> Result<QuestionAdmission, Error> {
    check(tx, &actor, &session, answers_later)?;
    if let Some(existing) = replay(
        tx,
        &actor,
        &session,
        &receipt.key.request,
        &submission,
        receipt.digest,
    )? {
        return Ok(QuestionAdmission::Existing(existing));
    }
    let key = &receipt.key;
    if receipt.state != QuestionState::Submitting || key.anchor.generation.len() != 64 {
        return Err(Error::InvalidRequest);
    }
    // One answer at a time is sent, and none once an answer is known to have arrived or the
    // question to have closed. An earlier answer left uncertain, as by a restart while it was
    // sent, gives way to this one, as the host still shows the question waiting, but keeps its
    // state: it may have arrived, and its transcript proof can still record it answered.
    let settled: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM question_attempts WHERE session_key=?1 AND agent_turn_id=?2
           AND agent_item_id=?3 AND state IN ('answered','closed'))",
        params![
            session.target.session_key().as_str(),
            key.turn.as_str(),
            key.item.as_str()
        ],
        |row| row.get(0),
    )?;
    if settled {
        return Err(Error::Conflict);
    }
    let inserted = tx.execute(
        "INSERT INTO question_attempts(session_key,request_id,agent_turn_id,agent_item_id,
             source_generation,source_position,blocking,actor_key,submission_id,answer_digest,state,updated_at_ms,attempt_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'submitting',?11,?12)
         ON CONFLICT DO NOTHING",
        params![session.target.session_key().as_str(),key.request,key.turn.as_str(),
            key.item.as_str(),key.anchor.generation,offset(key.anchor.opening)?,receipt.blocking,
            actor.key().as_slice(),submission.as_str(),receipt.digest.as_ref().map(|digest| digest.as_slice()),
            unix_millis().ok_or(Error::Internal)?,receipt.attempt_id.as_str()],
    )?;
    if inserted != 1 {
        return Err(Error::Conflict);
    }
    tx.execute(
        "INSERT INTO question_receipt_heads VALUES(?1,?2,?3)
         ON CONFLICT(session_key,request_id) DO UPDATE SET attempt_id=excluded.attempt_id",
        params![
            session.target.session_key().as_str(),
            key.request,
            receipt.attempt_id.as_str()
        ],
    )?;
    emit(tx, &session)?;
    Ok(QuestionAdmission::Reserved(receipt))
}

pub(super) fn replay(
    db: &Connection,
    actor: &Actor,
    session: &TranscriptSession,
    request: &str,
    submission: &SubmissionId,
    digest: Option<[u8; 32]>,
) -> Result<Option<QuestionReceipt>, Error> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {FIELDS},session_key FROM question_attempts WHERE actor_key=?1 AND submission_id=?2"
    ))?;
    let mut rows = query.query(params![actor.key().as_slice(), submission.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let found = receipt(row)?;
    if text(row, 9)? != session.target.session_key().as_str()
        || found.key.request != request
        || found.digest.is_none()
        || digest != found.digest
    {
        return Err(Error::IdempotencyConflict);
    }
    Ok(Some(found))
}

pub(super) fn receipt(row: &Row<'_>) -> Result<QuestionReceipt, Error> {
    let position: i64 = row.get(4)?;
    let digest = row
        .get::<_, Option<Vec<u8>>>(6)?
        .map(|bytes| bytes.try_into().map_err(|_| Error::Internal))
        .transpose()?;
    let state = question_state(text(row, 7)?)?;
    Ok(QuestionReceipt {
        attempt_id: parse(text(row, 8)?)?,
        key: QuestionKey {
            request: row.get(0)?,
            turn: parse(text(row, 1)?)?,
            item: parse(text(row, 2)?)?,
            anchor: QuestionAnchor {
                generation: row.get(3)?,
                opening: u64::try_from(position).map_err(|_| Error::Internal)?,
            },
        },
        blocking: row.get(5)?,
        state,
        digest,
    })
}

pub(super) fn question_state(value: &str) -> Result<QuestionState, Error> {
    Ok(match value {
        "pending" => QuestionState::Pending,
        "submitting" => QuestionState::Submitting,
        "answered" => QuestionState::Answered,
        "closed" => QuestionState::Closed,
        "unavailable" => QuestionState::Unavailable,
        "uncertain" => QuestionState::Uncertain,
        _ => return Err(Error::Internal),
    })
}

pub(super) fn offset(opening: u64) -> Result<i64, Error> {
    i64::try_from(opening).map_err(|_| Error::InvalidRequest)
}

pub(super) fn emit(
    tx: &mut WriteTransaction<'_>,
    session: &TranscriptSession,
) -> Result<(), Error> {
    crate::events::record(
        tx,
        &[
            ResourceKey::Run(Some(session.target.run_id().clone())),
            ResourceKey::Session(Some(session.target.session_key().clone())),
        ],
    )?;
    Ok(())
}
