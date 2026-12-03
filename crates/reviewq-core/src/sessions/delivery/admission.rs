//! One source of truth for durable user and automatic message admission.

use reviewq_protocol::ids::{DeliveryId, ReceiptId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{by_id, emit_delivery, purpose_label};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::receipts::record_receipt;
use crate::reports::authorize_feedback;
use crate::rows::parse;
use crate::sessions::linking::allow_target;
use crate::sessions::recovery::RecoveryReason;
use crate::sessions::{
    DeliveryOutcome, DeliveryReceipt, DeliveryReport, MessagePurpose, MessageReplay, SubmitMessage,
};

const OPERATION: &str = "message";

pub(in crate::sessions) fn admit(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    input: SubmitMessage,
) -> Result<Snapshot<DeliveryReceipt>, Error> {
    let registered = validate_target(tx, &actor, input.target.target())?;
    if registered != input.target {
        return Err(Error::Conflict);
    }
    if input.purpose.requires_new_turn()
        || (input.purpose == MessagePurpose::ReportFeedback) != input.report_ref.is_some()
    {
        return Err(Error::InvalidRequest);
    }
    let digest = request_digest(&input);
    let key = actor.key();
    if let Some((delivery, existing)) = find_receipt(tx, &key, OPERATION, &input.submission_id)? {
        if digest.as_slice() != existing {
            return Err(Error::IdempotencyConflict);
        }
        return snapshot(tx, by_id(tx, &delivery)?.ok_or(Error::Internal)?.receipt);
    }
    crate::sessions::recovery::cancel(tx, &input.target, RecoveryReason::SupersededByUserMessage)?;
    let current_report = input
        .report_ref
        .as_ref()
        .map(|report| authorize_feedback(tx, input.target.run_id(), report))
        .transpose()?
        .flatten();
    let (delivery_id, time) = insert_intent(
        tx,
        &actor,
        &input,
        OPERATION,
        &digest,
        current_report.as_ref(),
        None,
    )?;
    emit_delivery(tx, input.target.target())?;
    snapshot(
        tx,
        DeliveryReceipt {
            delivery_id,
            submission_id: input.submission_id,
            target: input.target.target().clone(),
            outcome: DeliveryOutcome::Queued,
            report_ref: input.report_ref.map(|reference| DeliveryReport {
                receipt_id: reference.receipt_id,
                report_hash: reference.report_hash,
                current_receipt_id: current_report,
            }),
            created_at_ms: time,
            updated_at_ms: time,
        },
    )
}

pub(in crate::sessions) fn insert_intent(
    tx: &mut WriteTransaction<'_>,
    actor: &Actor,
    input: &SubmitMessage,
    operation: &str,
    digest: &[u8; 32],
    current_report: Option<&ReceiptId>,
    batch_id: Option<&str>,
) -> Result<(DeliveryId, i64), Error> {
    let delivery_id: DeliveryId = parse(&Uuid::new_v4().to_string())?;
    let key = record_receipt(tx, actor, operation, &input.submission_id, digest)?;
    let quote = input
        .report_ref
        .as_ref()
        .and_then(|reference| reference.quote.as_ref());
    let offset = quote
        .map(|quote| i64::try_from(quote.offset()))
        .transpose()
        .map_err(|_| Error::Internal)?;
    let time = unix_millis().ok_or(Error::Internal)?;
    tx.execute(
        "INSERT INTO messages(message_id, actor_key, operation, submission_id, run_id, session_key, purpose,
                             body, receipt_id, report_hash, current_receipt_id, quoted_text, quoted_offset,
                             state, created_at_ms, updated_at_ms, followup_batch_id)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'queued', ?14, ?14, ?15)",
        params![
            delivery_id.as_str(), key.as_slice(), operation, input.submission_id.as_str(),
            input.target.run_id().as_str(), input.target.session_key().as_str(), purpose_label(input.purpose),
            input.text.as_str(), input.report_ref.as_ref().map(|r| r.receipt_id.as_str()),
            input.report_ref.as_ref().map(|r| r.report_hash.as_str()),
            current_report.map(|receipt| receipt.as_str()), quote.map(|q| q.text().as_str()), offset, time, batch_id,
        ],
    )?;
    tx.execute(
        "INSERT INTO outbox(delivery_id, due_at_ms) VALUES(?1, ?2)",
        params![delivery_id.as_str(), time],
    )?;
    tx.touch(crate::sessions::DELIVERY);
    Ok((delivery_id, time))
}

pub(in crate::sessions) fn replay(
    db: &Connection,
    actor: Actor,
    input: MessageReplay,
) -> Result<Option<Snapshot<DeliveryReceipt>>, Error> {
    let Some((id, stored_digest)) = find_receipt(db, &actor.key(), OPERATION, &input.submission)?
    else {
        return Ok(None);
    };
    let receipt = by_id(db, &id)?.ok_or(Error::Internal)?.receipt;
    let lead = validate_target(db, &actor, &receipt.target)?;
    if lead.review_id() != &input.review
        || input
            .session
            .as_ref()
            .is_some_and(|key| key != lead.session_key())
        || request_digest(&SubmitMessage::user_input(
            lead,
            input.submission,
            input.text,
            input.report,
        ))
        .as_slice()
            != stored_digest
    {
        return Err(Error::IdempotencyConflict);
    }
    snapshot(db, receipt).map(Some)
}

pub(in crate::sessions) fn read_receipt(
    connection: &Connection,
    actor: Actor,
    target: SessionTarget,
    submission_id: SubmissionId,
) -> Result<Snapshot<DeliveryReceipt>, Error> {
    validate_target(connection, &actor, &target)?;
    let (id, _) = find_receipt(connection, &actor.key(), OPERATION, &submission_id)?
        .ok_or(Error::NotFound)?;
    let receipt = by_id(connection, &id)?.ok_or(Error::Internal)?.receipt;
    if receipt.target != target {
        return Err(Error::NotFound);
    }
    snapshot(connection, receipt)
}

pub(in crate::sessions) fn validate_target(
    connection: &Connection,
    actor: &Actor,
    target: &SessionTarget,
) -> Result<LeadTarget, Error> {
    let lead =
        crate::sessions::lead_for_run(connection, target.run_id())?.ok_or(Error::NotFound)?;
    if lead.target() != target {
        return Err(Error::NotFound);
    }
    allow_target(connection, actor, &lead)?;
    Ok(lead)
}

pub(in crate::sessions) fn find_receipt(
    connection: &Connection,
    key: &[u8; 32],
    operation: &str,
    submission: &SubmissionId,
) -> Result<Option<(DeliveryId, Vec<u8>)>, Error> {
    let row = connection.query_row(
        "SELECT d.message_id, m.request_digest FROM mutation_receipts m
         JOIN messages d ON d.actor_key=m.actor_key AND d.operation=m.operation AND d.submission_id=m.submission_id
         WHERE m.actor_key=?1 AND m.operation=?2 AND m.submission_id=?3",
        params![key.as_slice(), operation, submission.as_str()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
    ).optional()?;
    row.map(|(id, digest)| Ok((parse(&id)?, digest)))
        .transpose()
}

pub(in crate::sessions) fn request_digest(input: &SubmitMessage) -> [u8; 32] {
    let mut digest = request_hasher([
        input.target.review_id().as_str(),
        input.target.run_id().as_str(),
        input.target.session_key().as_str(),
        purpose_label(input.purpose),
        input.text.as_str(),
    ]);
    let mut field = |value: &str| update_framed(&mut digest, value.as_bytes());
    if let Some(reference) = &input.report_ref {
        field(reference.receipt_id.as_str());
        field(reference.report_hash.as_str());
        if let Some(quote) = &reference.quote {
            field(quote.text().as_str());
            digest.update(quote.offset().to_be_bytes());
        }
    }
    digest.finalize().into()
}

/// The request digest's start: review, run, session, purpose and text, in that order.
pub(in crate::sessions) fn request_hasher(fields: [&str; 5]) -> Sha256 {
    let mut digest = Sha256::new();
    digest.update(b"reviewq.message.v1");
    for field in fields {
        update_framed(&mut digest, field.as_bytes());
    }
    digest
}
