//! Recording how a claimed delivery attempt ended, and what that moves for the message's
//! owner: a recovery, a retry or a follow-up batch.

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::SubmissionId;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{ErrorCode, params};

use super::{
    AWAITING_INPUT, ClaimKind, DeliveryClaim, DeliveryObservation, DeliveryOutcome,
    DeliveryReceipt, DeliveryWork, emit_delivery, matching_claim, outcome_label,
};
use crate::Error;
use crate::actions::apply_retry_delivery;
use crate::followups::apply_batch_delivery;
use crate::providers::agents::identity::LeadTarget;
use crate::queue;
use crate::sessions::questions::agent_questions;
use crate::sessions::readiness::{self, MessageReadiness, ReadinessBinding};
use crate::sessions::recovery;
use crate::sessions::session_state::sends_directly;

/// Who may settle a claim: its own attempt, or a polling lease that dropped the message
/// after it became uncertain.
enum Authority {
    Claim,
    LeaseDrop,
}

pub(in crate::sessions) fn finish(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
) -> Result<DeliveryReceipt, Error> {
    record_delivery_outcome(tx, claim, observation, Authority::Claim)
}

/// Called only after the bridge of an agent that fetches its messages identifies a definite
/// drop on the original offer.
pub(in crate::sessions) fn finish_dropped(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
) -> Result<DeliveryReceipt, Error> {
    if sends_directly(tx, claim.target.session_key().as_str())?
        || ClaimKind::from_work(&claim.work) != ClaimKind::Reconcile
    {
        return Err(Error::Conflict);
    }
    record_delivery_outcome(
        tx,
        claim,
        DeliveryObservation::NotSubmitted,
        Authority::LeaseDrop,
    )
}

fn record_delivery_outcome(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
    authority: Authority,
) -> Result<DeliveryReceipt, Error> {
    let mut stored = matching_claim(tx, &claim)?;
    let now = unix_millis().ok_or(Error::Internal)?;
    let acknowledged = matches!(observation, DeliveryObservation::Acknowledged);
    let awaiting_input = acknowledged
        || (stored.input_deadline_ms.is_some_and(|end| now < end)
            && matches!(
                observation,
                DeliveryObservation::Uncertain | DeliveryObservation::ReconcileFrom(_)
            ));
    let scan = match &observation {
        DeliveryObservation::ReconcileFrom(cursor)
            if !cursor.is_empty() && cursor.len() <= 2048 =>
        {
            (!awaiting_input).then(|| cursor.clone())
        }
        DeliveryObservation::ReconcileFrom(_) => return Err(Error::InvalidRequest),
        _ => None,
    };
    let uncertain_proof = match &observation {
        DeliveryObservation::UncertainInput { delivery_id, input }
            if delivery_id == &claim.delivery_id
                && claim.purpose.requires_new_turn()
                && stored
                    .raced_input
                    .as_ref()
                    .is_none_or(|previous| previous == input) =>
        {
            Some(input.clone())
        }
        DeliveryObservation::UncertainInput { .. } => return Err(Error::Conflict),
        _ => None,
    };
    if let DeliveryObservation::RecoveryAllowanceChanged(ref allowance) = observation {
        recovery::refresh_allowance(tx, &claim, allowance)?;
    }
    let terminal_answer = matches!(observation, DeliveryObservation::QuestionAlreadyAnswered);
    let outcome = match observation {
        DeliveryObservation::NotSubmitted if matches!(authority, Authority::LeaseDrop) => {
            DeliveryOutcome::Queued
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_)
            if ClaimKind::from_work(&claim.work) == ClaimKind::Dispatch =>
        {
            DeliveryOutcome::Queued
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_) => {
            return Err(Error::Conflict);
        }
        DeliveryObservation::Acknowledged
            if matches!(stored.receipt.outcome, DeliveryOutcome::Dispatching)
                && matches!(
                    claim.work,
                    DeliveryWork::Dispatch {
                        async_question: None,
                        ..
                    }
                )
                && !claim.purpose.requires_new_turn()
                && sends_directly(tx, claim.target.session_key().as_str())? =>
        {
            DeliveryOutcome::Dispatching
        }
        DeliveryObservation::Acknowledged => return Err(Error::Conflict),
        DeliveryObservation::Started { delivery_id, input } => {
            if delivery_id != claim.delivery_id
                || stored
                    .raced_input
                    .as_ref()
                    .is_some_and(|previous| previous != &input)
            {
                return Err(Error::Conflict);
            }
            DeliveryOutcome::Started(input)
        }
        DeliveryObservation::Rejected => DeliveryOutcome::Rejected,
        DeliveryObservation::QuestionAlreadyAnswered
            if stored.operation == agent_questions::OPERATION
                && ClaimKind::from_work(&claim.work) == ClaimKind::Dispatch =>
        {
            DeliveryOutcome::Rejected
        }
        DeliveryObservation::QuestionAlreadyAnswered => return Err(Error::Conflict),
        DeliveryObservation::Uncertain | DeliveryObservation::ReconcileFrom(_)
            if awaiting_input =>
        {
            DeliveryOutcome::Dispatching
        }
        DeliveryObservation::Uncertain
        | DeliveryObservation::ReconcileFrom(_)
        | DeliveryObservation::UncertainInput { .. } => DeliveryOutcome::Uncertain,
    };
    if stored.raced_input.is_some()
        && matches!(outcome, DeliveryOutcome::Queued | DeliveryOutcome::Rejected)
    {
        return Err(Error::Conflict);
    }
    let new_raced_input = uncertain_proof.is_some() && stored.raced_input.is_none();
    let state = outcome_label(&outcome);
    let prior = outcome_label(&stored.receipt.outcome);
    let receipt_changed = stored.receipt.outcome != outcome || new_raced_input || acknowledged;
    let timestamp = if receipt_changed {
        now.max(stored.receipt.updated_at_ms)
    } else {
        stored.receipt.updated_at_ms
    };
    if receipt_changed {
        let (turn, item) = match &outcome {
            DeliveryOutcome::Started(input) => {
                (Some(input.turn_id.as_str()), Some(input.entry_id.as_str()))
            }
            _ => (None, None),
        };
        let changed = tx.execute(
            "UPDATE messages SET state=?2, updated_at_ms=?3, agent_turn_id=?4, agent_input_id=?5,
                outcome_detail=CASE
                    WHEN ?7 THEN 'turn_start_unproved'
                    WHEN ?8 THEN ?9
                    WHEN ?2='started' OR outcome_detail=?9 THEN NULL
                    ELSE outcome_detail END
             WHERE message_id=?1 AND state=?6",
            params![
                claim.delivery_id.as_str(), state, timestamp, turn, item, prior, new_raced_input,
                acknowledged, AWAITING_INPUT,
            ],
        ).map_err(|error| {
            if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
                Error::Conflict
            } else {
                error.into()
            }
        })?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        emit_delivery(tx, &stored.receipt.target)?;
        if (state == "uncertain") != (prior == "uncertain") {
            crate::queue::advance(tx)?;
            crate::events::record(
                tx,
                &[
                    ResourceKey::Queue,
                    ResourceKey::Review(Some(stored.receipt.target.review_id().clone())),
                ],
            )?;
        }
    }
    match outcome {
        DeliveryOutcome::Started(_) | DeliveryOutcome::Rejected => {
            tx.execute(
                "DELETE FROM outbox WHERE delivery_id=?1",
                [claim.delivery_id.as_str()],
            )?;
        }
        _ => {
            let (retry_count, due_at_ms) = if acknowledged {
                (0, now)
            } else if let Some(end) = stored.input_deadline_ms.filter(|_| awaiting_input) {
                // Release the dispatch slot between reads and check again at the deadline.
                let count = stored.retry_count.saturating_add(1).min(4);
                (count, now.saturating_add(250_i64 << (count - 1)).min(end))
            } else if scan.is_some() {
                (stored.retry_count, now.saturating_add(250))
            } else {
                let count = if stored.input_deadline_ms.is_some() {
                    1
                } else {
                    stored.retry_count.saturating_add(1).min(7)
                };
                (count, now.saturating_add(1_000_i64 << (count - 1)))
            };
            tx.execute(
                "UPDATE outbox SET claim_kind=NULL,due_at_ms=?2,retry_count=?3,reconcile_cursor=?4,
                    uncertain_turn_id=coalesce(?5,uncertain_turn_id),uncertain_input_id=coalesce(?6,uncertain_input_id)
                 WHERE delivery_id=?1",
                params![claim.delivery_id.as_str(),due_at_ms,retry_count,scan,
                    uncertain_proof.as_ref().map(|input|input.turn_id.as_str()),
                    uncertain_proof.as_ref().map(|input|input.entry_id.as_str())],
            )?;
        }
    }
    if let Some(guard) = readiness::read_guard(tx, &claim.delivery_id)? {
        advance_owner(
            tx,
            &claim.target,
            &stored.receipt.submission_id,
            &guard,
            &outcome,
            now,
        )?;
    }
    if stored.operation == agent_questions::OPERATION {
        agent_questions::advance(
            tx,
            claim.target.target(),
            &claim.delivery_id,
            &outcome,
            terminal_answer,
        )?;
    }
    tx.touch(crate::sessions::DELIVERY);
    stored.receipt.outcome = outcome;
    stored.receipt.updated_at_ms = timestamp;
    Ok(stored.receipt)
}

/// Moves what the message's owner waits on, a recovery, a follow-up batch or a retry, after
/// its delivery ended as `outcome`.
pub(super) fn advance_owner(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &MessageReadiness,
    outcome: &DeliveryOutcome,
    timestamp: i64,
) -> Result<(), Error> {
    if matches!(outcome, DeliveryOutcome::Uncertain) {
        return uncertain(tx, target, submission, guard, timestamp);
    }
    if !matches!(
        outcome,
        DeliveryOutcome::Started(_) | DeliveryOutcome::Rejected
    ) {
        return Ok(());
    }
    let resource = match &guard.binding {
        ReadinessBinding::Recovery(auth) => {
            return recovery::advance(tx, target, submission, auth, outcome, timestamp);
        }
        ReadinessBinding::Followup(batch) => {
            apply_batch_delivery(tx, target, batch, submission, outcome, timestamp)?
                .then_some(ResourceKey::Followup(Some(target.review_id().clone())))
        }
        ReadinessBinding::Action(action) => {
            apply_retry_delivery(tx, action, submission, outcome, timestamp)?
                .then_some(ResourceKey::Action(Some(target.run_id().clone())))
        }
    };
    if let Some(resource) = resource {
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[
                resource,
                ResourceKey::Queue,
                ResourceKey::Review(Some(target.review_id().clone())),
            ],
        )?;
    }
    Ok(())
}

fn uncertain(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &MessageReadiness,
    time: i64,
) -> Result<(), Error> {
    let resource = match &guard.binding {
        ReadinessBinding::Recovery(auth) => {
            return recovery::advance(
                tx,
                target,
                submission,
                auth,
                &DeliveryOutcome::Uncertain,
                time,
            );
        }
        ReadinessBinding::Action(action) => {
            apply_retry_delivery(tx, action, submission, &DeliveryOutcome::Uncertain, time)?
                .then_some(ResourceKey::Action(Some(target.run_id().clone())))
        }
        ReadinessBinding::Followup(batch) => apply_batch_delivery(
            tx,
            target,
            batch,
            submission,
            &DeliveryOutcome::Uncertain,
            time,
        )?
        .then_some(ResourceKey::Followup(Some(target.review_id().clone()))),
    };
    if let Some(resource) = resource {
        queue::advance(tx)?;
        crate::events::record(tx, &[resource, ResourceKey::Queue])?;
    }
    Ok(())
}
