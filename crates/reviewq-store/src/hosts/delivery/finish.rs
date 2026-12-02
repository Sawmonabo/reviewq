//! Recording how a claimed delivery attempt ended.

use reviewq_app::access::AppError;
use reviewq_app::hosts::identity::HostProvider;
use reviewq_app::hosts::{
    DeliveryClaim, DeliveryObservation, DeliveryOutcome, DeliveryReceipt, DeliveryWork,
};
use reviewq_protocol::events::ResourceKey;
use reviewq_utils::clock::unix_millis;
use rusqlite::{ErrorCode, params};

use super::{
    AWAITING_NATIVE_INPUT, ClaimKind, async_answers, emit_delivery, matching_claim, outcome_label,
    workflow,
};
use crate::StoreError;
use crate::connection::WriteTx;

pub(in crate::hosts) fn finish(
    tx: &mut WriteTx<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
) -> Result<DeliveryReceipt, StoreError> {
    finish_with(tx, claim, observation, CompletionAuthority::Claim)
}

/// Called only after the Claude bridge identifies a definite drop on the original offer.
pub(in crate::hosts) fn finish_claude_drop(
    tx: &mut WriteTx<'_>,
    claim: DeliveryClaim,
) -> Result<DeliveryReceipt, StoreError> {
    if claim.target.binding().identity().provider() != HostProvider::Claude
        || ClaimKind::from_work(&claim.work) != ClaimKind::Reconcile
    {
        return Err(AppError::Conflict.into());
    }
    finish_with(
        tx,
        claim,
        DeliveryObservation::NotSubmitted,
        CompletionAuthority::ClaudeDrop,
    )
}

enum CompletionAuthority {
    Claim,
    ClaudeDrop,
}

fn finish_with(
    tx: &mut WriteTx<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
    authority: CompletionAuthority,
) -> Result<DeliveryReceipt, StoreError> {
    let mut stored = matching_claim(&tx.sql, &claim)?;
    let now = unix_millis().ok_or(AppError::Internal)?;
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
        DeliveryObservation::ReconcileFrom(_) => return Err(AppError::InvalidRequest.into()),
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
        DeliveryObservation::UncertainInput { .. } => return Err(AppError::Conflict.into()),
        _ => None,
    };
    if let DeliveryObservation::RecoveryAllowanceChanged(ref allowance) = observation {
        crate::hosts::recovery::refresh_allowance(&tx.sql, &claim, allowance)?;
    }
    let terminal_answer = matches!(observation, DeliveryObservation::QuestionAlreadyAnswered);
    let outcome = match observation {
        DeliveryObservation::NotSubmitted
            if matches!(authority, CompletionAuthority::ClaudeDrop) =>
        {
            DeliveryOutcome::Queued
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_)
            if ClaimKind::from_work(&claim.work) == ClaimKind::Dispatch =>
        {
            DeliveryOutcome::Queued
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_) => {
            return Err(AppError::Conflict.into());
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
                && claim.target.binding().identity().provider() == HostProvider::Codex =>
        {
            DeliveryOutcome::Dispatching
        }
        DeliveryObservation::Acknowledged => return Err(AppError::Conflict.into()),
        DeliveryObservation::Started { delivery_id, input } => {
            if delivery_id != claim.delivery_id
                || stored
                    .raced_input
                    .as_ref()
                    .is_some_and(|previous| previous != &input)
            {
                return Err(AppError::Conflict.into());
            }
            DeliveryOutcome::Started(input)
        }
        DeliveryObservation::Rejected => DeliveryOutcome::Rejected,
        DeliveryObservation::QuestionAlreadyAnswered
            if stored.operation == async_answers::OPERATION
                && ClaimKind::from_work(&claim.work) == ClaimKind::Dispatch =>
        {
            DeliveryOutcome::Rejected
        }
        DeliveryObservation::QuestionAlreadyAnswered => return Err(AppError::Conflict.into()),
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
        return Err(AppError::Conflict.into());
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
        let changed = tx.sql.execute(
            "UPDATE messages SET state=?2, updated_at_ms=?3, native_turn_id=?4, native_input_id=?5,
                outcome_detail=CASE
                    WHEN ?7 THEN 'native_turn_start_unproved'
                    WHEN ?8 THEN ?9
                    WHEN ?2='started' OR outcome_detail=?9 THEN NULL
                    ELSE outcome_detail END
             WHERE message_id=?1 AND state=?6",
            params![
                claim.delivery_id.as_str(), state, timestamp, turn, item, prior, new_raced_input,
                acknowledged, AWAITING_NATIVE_INPUT,
            ],
        ).map_err(|error| {
            if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
                StoreError::from(AppError::Conflict)
            } else {
                error.into()
            }
        })?;
        if changed != 1 {
            return Err(AppError::Conflict.into());
        }
        emit_delivery(tx, &stored.receipt.target)?;
        if (state == "uncertain") != (prior == "uncertain") {
            crate::workspace::advance_queue(&tx.sql)?;
            tx.emit(&[
                ResourceKey::Queue,
                ResourceKey::Review(Some(stored.receipt.target.review_id().clone())),
            ])?;
        }
    }
    match outcome {
        DeliveryOutcome::Started(_) | DeliveryOutcome::Rejected => {
            tx.sql.execute(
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
            tx.sql.execute(
                "UPDATE outbox SET claim_kind=NULL,due_at_ms=?2,retry_count=?3,reconcile_cursor=?4,
                    uncertain_turn_id=coalesce(?5,uncertain_turn_id),uncertain_input_id=coalesce(?6,uncertain_input_id)
                 WHERE delivery_id=?1",
                params![claim.delivery_id.as_str(),due_at_ms,retry_count,scan,
                    uncertain_proof.as_ref().map(|input|input.turn_id.as_str()),
                    uncertain_proof.as_ref().map(|input|input.entry_id.as_str())],
            )?;
        }
    }
    if let Some(guard) = workflow::read_guard(&tx.sql, &claim.delivery_id)? {
        workflow::advance(
            tx,
            &claim.target,
            &stored.receipt.submission_id,
            &guard,
            &outcome,
            now,
        )?;
    }
    if stored.operation == async_answers::OPERATION {
        async_answers::advance(
            tx,
            claim.target.target(),
            &claim.delivery_id,
            &outcome,
            terminal_answer,
        )?;
    }
    tx.delivery_changed = true;
    stored.receipt.outcome = outcome;
    stored.receipt.updated_at_ms = timestamp;
    Ok(stored.receipt)
}
