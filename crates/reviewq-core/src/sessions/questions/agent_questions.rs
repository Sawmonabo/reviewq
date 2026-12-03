//! Answers sent to an agent's asynchronous questions as messages, and the questions it holds
//! open.

use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{DeliveryId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use super::answers::{offset, question_state};
use crate::Error;
use crate::actor::Actor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::queue;
use crate::rows::{parse, text};
use crate::sessions::delivery::{find_receipt, insert_intent};
use crate::sessions::recovery::RecoveryReason;
use crate::sessions::session_state::sends_directly;
use crate::sessions::{
    AsyncQuestionDispatch, DeliveryOutcome, MessageBody, ObservedAgentQuestion, QuestionAnchor,
    QuestionKey, SubmitMessage,
};
use crate::transcripts::TranscriptSession;
use crate::transcripts::session;

pub(in crate::sessions) const OPERATION: &str = "async_question_answer";
const FIELDS: &str =
    "q.request_id,q.agent_turn_id,q.agent_item_id,q.source_generation,q.source_position,
                       q.source_line_sha256,q.occurred_at_ms,q.state";

pub(in crate::sessions) fn list(
    db: &Connection,
    session: &TranscriptSession,
    request: Option<&str>,
    active: bool,
) -> Result<Vec<ObservedAgentQuestion>, Error> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT {FIELDS} FROM agent_questions q
         WHERE (q.run_id,q.session_key)=(?1,?2) AND (?3 IS NULL OR q.request_id=?3)
           AND (NOT ?4 OR q.state IN ('pending','submitting','uncertain'))
         ORDER BY (q.state IN ('pending','submitting','uncertain')) DESC,q.occurred_at_ms DESC,q.request_id LIMIT 8",
    ))?;
    let mut rows = statement.query(params![
        session.target.run_id().as_str(),
        session.target.session_key().as_str(),
        request,
        active
    ])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        found.push(evidence(row)?);
    }
    Ok(found)
}

pub(crate) fn remember(
    db: &Connection,
    session: &TranscriptSession,
    evidence: &ObservedAgentQuestion,
) -> Result<bool, Error> {
    let state = match evidence.state {
        QuestionState::Pending => "pending",
        QuestionState::Answered => "answered",
        _ => return Err(Error::InvalidRequest),
    };
    let changed = db.execute(
        "INSERT INTO agent_questions(run_id,session_key,request_id,agent_turn_id,agent_item_id,
            source_generation,source_position,source_line_sha256,occurred_at_ms,state)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(session_key,agent_turn_id,agent_item_id) DO UPDATE SET state='answered'
         WHERE excluded.state='answered' AND state IN ('pending','submitting','uncertain')
           AND (run_id,request_id,source_generation,source_position,source_line_sha256,occurred_at_ms)=
             (excluded.run_id,excluded.request_id,excluded.source_generation,excluded.source_position,
              excluded.source_line_sha256,excluded.occurred_at_ms)",
        params![session.target.run_id().as_str(), session.target.session_key().as_str(),
            evidence.key.request, evidence.key.turn.as_str(), evidence.key.item.as_str(),
            evidence.key.anchor.generation, offset(evidence.key.anchor.opening)?,
            evidence.line_sha256.as_str(), evidence.occurred_at_ms, state],
    )?;
    Ok(changed != 0)
}

/// Admits the answer to `question`, after the caller checked `session` in the same transaction.
pub(super) fn admit(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    session: TranscriptSession,
    submission: SubmissionId,
    question: ObservedAgentQuestion,
    body: MessageBody,
    digest: [u8; 32],
) -> Result<QuestionState, Error> {
    let target = &session.target;
    if body.as_str().len() > 48_000 {
        return Err(Error::PayloadTooLarge);
    }
    let digest = request_digest(target, &question.key.request, digest);
    if let Some(state) = replay(
        tx,
        &actor,
        target,
        &submission,
        &question.key.request,
        &digest,
    )? {
        return Ok(state);
    }
    if question.state != QuestionState::Pending || !review_open(tx, target)? {
        return Err(Error::PreconditionFailed);
    }
    let current = list(tx, &session, Some(&question.key.request), false)?
        .pop()
        .ok_or(Error::NotFound)?;
    if current != question {
        return Err(Error::StaleRevision);
    }
    let address = LeadTarget::new(target.clone(), session.binding.clone());
    crate::sessions::recovery::cancel(tx, &address, RecoveryReason::SupersededByUserMessage)?;
    let input = SubmitMessage::user_input(address, submission, body, None);
    let (delivery, _) = insert_intent(tx, &actor, &input, OPERATION, &digest, None, None)?;
    // New answers store the service delivery ID. Historical imports hold their original submission ID
    // and cannot become dispatch authority because they have no matching admitted delivery.
    let changed = tx.execute(
        "UPDATE agent_questions SET state='submitting',answer_submission_id=?4
         WHERE (run_id,session_key,request_id)=(?1,?2,?3) AND state='pending' AND answer_submission_id IS NULL",
        params![target.run_id().as_str(), target.session_key().as_str(), question.key.request, delivery.as_str()],
    )?;
    if changed != 1 {
        return Err(Error::StaleRevision);
    }
    emit(tx, target)?;
    Ok(QuestionState::Submitting)
}

pub(super) fn replay(
    db: &Connection,
    actor: &Actor,
    target: &SessionTarget,
    submission: &SubmissionId,
    request: &str,
    digest: &[u8; 32],
) -> Result<Option<QuestionState>, Error> {
    let Some((delivery, recorded)) = find_receipt(db, &actor.key(), OPERATION, submission)? else {
        return Ok(None);
    };
    if recorded.as_slice() != digest {
        return Err(Error::IdempotencyConflict);
    }
    let state = db
        .query_row(
            "SELECT state FROM agent_questions
         WHERE (run_id,session_key,request_id,answer_submission_id)=(?1,?2,?3,?4)",
            params![
                target.run_id().as_str(),
                target.session_key().as_str(),
                request,
                delivery.as_str()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::IdempotencyConflict)?;
    Ok(Some(question_state(&state)?))
}

pub(super) fn request_digest(target: &SessionTarget, request: &str, answer: [u8; 32]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"reviewq.async_question_answer.v1");
    for field in [
        target.review_id().as_str(),
        target.run_id().as_str(),
        target.session_key().as_str(),
        request,
    ] {
        update_framed(&mut digest, field.as_bytes());
    }
    digest.update(answer);
    digest.finalize().into()
}

pub(in crate::sessions) fn binding(
    db: &Connection,
    target: &SessionTarget,
) -> Result<TranscriptSession, Error> {
    let session = session::load(
        db,
        &Actor::local_operator(),
        target.run_id().clone(),
        target.session_key().clone(),
    )?;
    // An answer goes as a message ReviewQ sends the session itself.
    if session.target != *target || !sends_directly(db, target.session_key().as_str())? {
        return Err(Error::Conflict);
    }
    Ok(session)
}

pub(in crate::sessions) fn for_delivery(
    db: &Connection,
    target: &SessionTarget,
    delivery: &DeliveryId,
) -> Result<Option<AsyncQuestionDispatch>, Error> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT {FIELDS} FROM agent_questions q
         WHERE (q.run_id,q.session_key,q.answer_submission_id)=(?1,?2,?3) AND q.state='submitting'",
    ))?;
    let mut rows = statement.query(params![
        target.run_id().as_str(),
        target.session_key().as_str(),
        delivery.as_str()
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let question = evidence(row)?;
    if rows.next()?.is_some() {
        return Err(Error::Conflict);
    }
    Ok(Some(AsyncQuestionDispatch {
        session: binding(db, target)?,
        question,
    }))
}

pub(in crate::sessions) fn review_open(
    db: &Connection,
    target: &SessionTarget,
) -> Result<bool, Error> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM reviews r JOIN settings_projects p USING(origin,project_id)
                       WHERE r.review_id=?1 AND r.state='open')",
        [target.review_id().as_str()],
        |row| row.get(0),
    )?)
}

pub(in crate::sessions) fn advance(
    tx: &mut WriteTransaction<'_>,
    target: &SessionTarget,
    delivery: &DeliveryId,
    outcome: &DeliveryOutcome,
    terminal_answer: bool,
) -> Result<(), Error> {
    let state = match outcome {
        DeliveryOutcome::Started(_) => "answered",
        DeliveryOutcome::Rejected if terminal_answer => "answered",
        DeliveryOutcome::Rejected => "unavailable",
        DeliveryOutcome::Uncertain => "uncertain",
        _ => return Ok(()),
    };
    if tx.execute(
        "UPDATE agent_questions SET state=?4
         WHERE (run_id,session_key,answer_submission_id)=(?1,?2,?3)
           AND state IN ('submitting','uncertain') AND state IS NOT ?4",
        params![
            target.run_id().as_str(),
            target.session_key().as_str(),
            delivery.as_str(),
            state
        ],
    )? != 0
    {
        emit(tx, target)?;
    }
    Ok(())
}

fn emit(tx: &mut WriteTransaction<'_>, target: &SessionTarget) -> Result<(), Error> {
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Review(Some(target.review_id().clone())),
            ResourceKey::Run(Some(target.run_id().clone())),
            ResourceKey::Session(Some(target.session_key().clone())),
            ResourceKey::History(Some(target.session_key().clone())),
        ],
    )?;
    Ok(())
}

fn evidence(row: &Row<'_>) -> Result<ObservedAgentQuestion, Error> {
    Ok(ObservedAgentQuestion {
        key: QuestionKey {
            request: row.get(0)?,
            turn: parse(text(row, 1)?)?,
            item: parse(text(row, 2)?)?,
            anchor: QuestionAnchor {
                generation: row.get(3)?,
                opening: u64::try_from(row.get::<_, i64>(4)?).map_err(|_| Error::Internal)?,
            },
        },
        line_sha256: parse(text(row, 5)?)?,
        occurred_at_ms: row.get(6)?,
        state: question_state(text(row, 7)?)?,
    })
}
