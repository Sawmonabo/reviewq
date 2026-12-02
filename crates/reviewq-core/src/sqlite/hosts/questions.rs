use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{ReceiptId, RunId, SessionKey, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, Row, params};

use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::hosts::identity::HostProvider;
use crate::hosts::{
    MessageBody, ObservedAsyncQuestion, QuestionAdmission, QuestionAnchor, QuestionKey,
    QuestionReceipt, QuestionStatus, QuestionStore,
};
use crate::rows::{parse, text};
use crate::transcripts::TranscriptSession;
use crate::transcripts::session;

pub(super) mod async_answers;
pub(crate) use async_answers::remember as remember_async;

pub(crate) fn active_async(
    db: &Connection,
    session: &TranscriptSession,
) -> Result<Vec<ObservedAsyncQuestion>, Error> {
    async_answers::list(db, session, None, true)
}

const FIELDS: &str = "request_id,native_turn_id,native_item_id,source_generation,source_position,
                     blocking,answer_digest,state,attempt_id";

impl QuestionStore for Core {
    fn current_session(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<TranscriptSession, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| session::load(db, &actor, run, session))
                .await
        })
    }

    fn observed_async_questions(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<ObservedAsyncQuestion>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    check(db, &actor, &session)?;
                    async_answers::list(db, &session, request.as_deref(), false)
                })
                .await
        })
    }

    fn admit_async_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        question: ObservedAsyncQuestion,
        body: MessageBody,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<QuestionStatus, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    async_answers::admit(tx, actor, session, submission, question, body, digest)
                })
                .await
        })
    }

    fn replay_async_answer(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        request: String,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<Option<QuestionStatus>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    check(db, &actor, &session)?;
                    let digest = async_answers::request_digest(&session.target, &request, digest);
                    async_answers::replay(
                        db,
                        &actor,
                        &session.target,
                        &submission,
                        &request,
                        &digest,
                    )
                })
                .await
        })
    }

    fn question_attempts(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionReceipt>, Error>> {
        Box::pin(async move {
            self.store()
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
                    let mut rows =
                        read.query(rusqlite::params_from_iter(values[..count].iter()))?;
                    let mut receipts = Vec::new();
                    while let Some(row) = rows.next()? {
                        receipts.push(receipt(row)?);
                    }
                    Ok(receipts)
                })
                .await
        })
    }

    fn replay_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        request: String,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<Option<QuestionReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    check(db, &actor, &session)?;
                    replay(db, &actor, &session, &request, &submission, Some(digest))
                })
                .await
        })
    }

    fn reserve_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        submission: SubmissionId,
        receipt: QuestionReceipt,
    ) -> BoxFuture<'_, Result<QuestionAdmission, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| reserve(tx, actor, session, submission, receipt))
                .await
        })
    }

    fn settle_question(
        &self,
        actor: Actor,
        session: TranscriptSession,
        key: QuestionKey,
        attempt_id: ReceiptId,
        state: QuestionStatus,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                check(tx, &actor, &session)?;
                let state = match state {
                    QuestionStatus::Answered => "answered",
                    QuestionStatus::Closed => "closed",
                    QuestionStatus::Uncertain => "uncertain",
                    QuestionStatus::Unavailable => "unavailable",
                    _ => return Err(Error::InvalidRequest),
                };
                let changed = tx.execute(
                    "UPDATE question_attempts SET state=?7,updated_at_ms=?8
                     WHERE session_key=?1 AND request_id=?2 AND native_turn_id=?3 AND native_item_id=?4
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
        })
    }
}

fn check(db: &Connection, actor: &Actor, session: &TranscriptSession) -> Result<(), Error> {
    let current = session::load(
        db,
        actor,
        session.target.run_id().clone(),
        session.target.session_key().clone(),
    )?;
    if current != *session || current.binding.identity().provider() != HostProvider::Codex {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn reserve(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    session: TranscriptSession,
    submission: SubmissionId,
    receipt: QuestionReceipt,
) -> Result<QuestionAdmission, Error> {
    check(tx, &actor, &session)?;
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
    if receipt.state != QuestionStatus::Submitting || key.anchor.generation.len() != 64 {
        return Err(Error::InvalidRequest);
    }
    // One answer at a time is sent, and none once an answer is known to have arrived or the
    // question to have closed. An earlier answer left uncertain, as by a restart while it was
    // sent, gives way to this one, as the host still shows the question waiting, but keeps its
    // state: it may have arrived, and its transcript proof can still record it answered.
    let settled: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM question_attempts WHERE session_key=?1 AND native_turn_id=?2
           AND native_item_id=?3 AND state IN ('answered','closed'))",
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
        "INSERT INTO question_attempts(session_key,request_id,native_turn_id,native_item_id,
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

fn replay(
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

fn receipt(row: &Row<'_>) -> Result<QuestionReceipt, Error> {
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

fn question_state(value: &str) -> Result<QuestionStatus, Error> {
    Ok(match value {
        "pending" => QuestionStatus::Pending,
        "submitting" => QuestionStatus::Submitting,
        "answered" => QuestionStatus::Answered,
        "closed" => QuestionStatus::Closed,
        "unavailable" => QuestionStatus::Unavailable,
        "uncertain" => QuestionStatus::Uncertain,
        _ => return Err(Error::Internal),
    })
}

fn offset(opening: u64) -> Result<i64, Error> {
    i64::try_from(opening).map_err(|_| Error::InvalidRequest)
}

fn emit(tx: &mut WriteTransaction<'_>, session: &TranscriptSession) -> Result<(), Error> {
    crate::events::record(
        tx,
        &[
            ResourceKey::Run(Some(session.target.run_id().clone())),
            ResourceKey::Session(Some(session.target.session_key().clone())),
        ],
    )?;
    Ok(())
}
