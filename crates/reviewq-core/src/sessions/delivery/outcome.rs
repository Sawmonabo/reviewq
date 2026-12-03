//! Recording how a claimed delivery attempt ended, by the arrival rule's result, and what that
//! moves for the message's owner: a recovery, a retry, a follow-up batch or an answer.

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{SubmissionId, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{ErrorCode, params};

use super::{
    ClaimKind, Delivery, DeliveryClaim, DeliveryObservation, DeliveryOutcome, DeliveryReceipt,
    HELD, INPUT_OBSERVATION_MS, emit_delivery, matching_claim,
};
use crate::Error;
use crate::actions::apply_retry_delivery;
use crate::followups::apply_batch_delivery;
use crate::providers::agents::identity::LeadTarget;
use crate::queue;
use crate::sessions::arrival::{Arrival, ArrivedInput, NextRead, NoProofCause};
use crate::sessions::questions::agent_questions;
use crate::sessions::readiness::{self, MessageReadiness, ReadinessBinding};
use crate::sessions::recovery;
use crate::sessions::session_state::sends_directly;

/// Who may settle a claim: its own attempt, or a polling lease that dropped the message after
/// it was rejected without proof.
enum Authority {
    Claim,
    LeaseDrop,
}

/// What a settled message moves for the owner that waits on it.
#[derive(Clone, Copy)]
pub(crate) enum Settled<'a> {
    Started(&'a ArrivedInput),
    /// The agent, or ReviewQ's own check, refused it: its owner may try again.
    Refused,
    /// Its watch ended and no record shows it.
    Unproved,
}

/// Which `Settled` a recorded result gives, before the result is stored.
#[derive(Clone, Copy)]
enum Unsettled {
    Started,
    Refused,
    Unproved,
}

/// What becomes of the message's outbox row.
enum Row {
    Delete,
    /// Read again at the pace `paced` gives, with the turn whose end decides it when one became
    /// known, and what the read hands the next one when it says. `replied` when the agent's
    /// success reply just came, which starts the first look.
    Keep {
        turn: Option<TurnId>,
        replied: bool,
        next: Option<Box<NextRead>>,
    },
    /// Back in line to be sent again.
    Requeue,
}

pub(in crate::sessions) fn finish(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
) -> Result<DeliveryReceipt, Error> {
    record_delivery_outcome(tx, claim, observation, Authority::Claim)
}

/// Called only after the bridge of an agent that fetches its messages identifies a definite
/// drop on the original offer of a message rejected without proof.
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

/// Ends the watch of a message rejected without proof, under its reconcile `claim`: its outbox
/// row goes, and what waited on it moves on as for a message that never arrived.
pub(in crate::sessions) fn end_watch(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
) -> Result<(), Error> {
    let stored = matching_claim(tx, &claim)?;
    if !stored.watched {
        return Err(Error::Conflict);
    }
    let now = unix_millis().ok_or(Error::Internal)?;
    tx.execute(
        "DELETE FROM outbox WHERE delivery_id=?1",
        [claim.delivery_id.as_str()],
    )?;
    settle_owner(tx, &claim, &stored, Settled::Unproved, false, now)?;
    tx.touch(crate::sessions::DELIVERY);
    Ok(())
}

/// Moves what the message's owner waits on, a recovery, a follow-up batch or a retry, once its
/// delivery `settled`.
pub(super) fn apply_outcome(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &MessageReadiness,
    settled: Settled<'_>,
    timestamp: i64,
) -> Result<(), Error> {
    let resource = match &guard.binding {
        ReadinessBinding::Recovery(auth) => {
            return recovery::advance(tx, target, submission, auth, settled);
        }
        ReadinessBinding::Followup(batch) => {
            apply_batch_delivery(tx, target, batch, submission, settled, timestamp)?
                .then_some(ResourceKey::Followup(Some(target.review_id().clone())))
        }
        ReadinessBinding::Action(action) => {
            apply_retry_delivery(tx, action, submission, settled, timestamp)?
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

/// When the quick first look at a sent message ends: `INPUT_OBSERVATION_MS` after its last
/// change, which the agent's success reply makes.
pub(super) fn first_look_end(delivery: &Delivery) -> i64 {
    delivery
        .receipt
        .updated_at_ms
        .saturating_add(INPUT_OBSERVATION_MS)
}

fn record_delivery_outcome(
    tx: &mut WriteTransaction<'_>,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
    authority: Authority,
) -> Result<DeliveryReceipt, Error> {
    let mut stored = matching_claim(tx, &claim)?;
    let now = unix_millis().ok_or(Error::Internal)?;
    let kind = ClaimKind::from_work(&claim.work);
    if let DeliveryObservation::RecoveryAllowanceChanged(ref allowance) = observation {
        recovery::refresh_allowance(tx, &claim, allowance)?;
    }
    let terminal_answer = matches!(observation, DeliveryObservation::QuestionAlreadyAnswered);
    let sent = matches!(stored.receipt.outcome, DeliveryOutcome::Dispatching);
    let watched = stored.watched;
    // What the message becomes, what becomes of its outbox row, and what moves its owner on.
    let (outcome, row, settled) = match observation {
        DeliveryObservation::NotSubmitted if matches!(authority, Authority::LeaseDrop) => {
            (DeliveryOutcome::Queued, Row::Requeue, None)
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_)
            if kind == ClaimKind::Dispatch =>
        {
            (DeliveryOutcome::Queued, Row::Requeue, None)
        }
        DeliveryObservation::NotSubmitted | DeliveryObservation::RecoveryAllowanceChanged(_) => {
            return Err(Error::Conflict);
        }
        DeliveryObservation::Rejected => (
            DeliveryOutcome::Rejected,
            Row::Delete,
            Some(Unsettled::Refused),
        ),
        DeliveryObservation::QuestionAlreadyAnswered
            if stored.operation == agent_questions::OPERATION && kind == ClaimKind::Dispatch =>
        {
            (
                DeliveryOutcome::Rejected,
                Row::Delete,
                Some(Unsettled::Refused),
            )
        }
        DeliveryObservation::QuestionAlreadyAnswered => return Err(Error::Conflict),
        DeliveryObservation::Arrival(arrival) => decide(arrival, None, sent, watched, kind)?,
        DeliveryObservation::Read(arrival, next) => {
            decide(arrival, Some(next), sent, watched, kind)?
        }
    };
    let replied = matches!(row, Row::Keep { replied: true, .. });
    let state = outcome.state().as_str();
    let prior = stored.receipt.outcome.state().as_str();
    let receipt_changed = stored.receipt.outcome != outcome || replied;
    let timestamp = if receipt_changed {
        now.max(stored.receipt.updated_at_ms)
    } else {
        stored.receipt.updated_at_ms
    };
    if receipt_changed {
        let (turn, item) = match &outcome {
            DeliveryOutcome::Started(input) => (
                Some(input.turn_id.as_str()),
                input.entry_id.as_ref().map(|entry| entry.as_str()),
            ),
            _ => (None, None),
        };
        let changed = tx
            .execute(
                "UPDATE messages SET state=?2, updated_at_ms=?3, agent_turn_id=?4, agent_input_id=?5,
                    outcome_detail=CASE
                        WHEN ?2<>?6 AND (?2='started' OR outcome_detail=?7) THEN NULL
                        ELSE outcome_detail END
                 WHERE message_id=?1 AND state=?6",
                params![
                    claim.delivery_id.as_str(),
                    state,
                    timestamp,
                    turn,
                    item,
                    prior,
                    HELD
                ],
            )
            .map_err(|error| {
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
    }
    match row {
        Row::Delete => {
            tx.execute(
                "DELETE FROM outbox WHERE delivery_id=?1",
                [claim.delivery_id.as_str()],
            )?;
        }
        Row::Requeue => {
            let count = stored.retry_count.saturating_add(1).min(7);
            update_row(
                tx,
                &claim,
                now.saturating_add(1_000_i64 << (count - 1)),
                count,
                None,
                None,
            )?;
        }
        Row::Keep {
            turn,
            replied,
            next,
        } => {
            let (count, due) = if replied {
                (0, now)
            } else if matches!(outcome, DeliveryOutcome::Dispatching)
                && now < first_look_end(&stored)
            {
                // The first look: the gap since the reply, at least 250 ms, so the reads
                // double until the look ends.
                let since = now.saturating_sub(stored.receipt.updated_at_ms).max(250);
                (
                    stored.retry_count,
                    now.saturating_add(since).min(first_look_end(&stored)),
                )
            } else {
                let count = stored.retry_count.saturating_add(1).min(7);
                (count, now.saturating_add(1_000_i64 << (count - 1)))
            };
            update_row(tx, &claim, due, count, turn.as_ref(), next.as_deref())?;
        }
    }
    let settled = settled.map(|settled| match (settled, &outcome) {
        (Unsettled::Started, DeliveryOutcome::Started(input)) => Settled::Started(input),
        (Unsettled::Unproved, _) => Settled::Unproved,
        _ => Settled::Refused,
    });
    if let Some(settled) = settled {
        settle_owner(tx, &claim, &stored, settled, terminal_answer, now)?;
    }
    tx.touch(crate::sessions::DELIVERY);
    stored.receipt.outcome = outcome;
    stored.receipt.updated_at_ms = timestamp;
    Ok(stored.receipt)
}

/// What a written message becomes by the arrival rule's result, what becomes of its outbox row
/// and what moves its owner on: a refusal at once, a message rejected without proof only at its
/// watch's end, which comes with the server that held the request or with a conversation that
/// is not where the message was sent. `next` is what a read hands the next one, kept with the
/// row.
fn decide(
    arrival: Arrival,
    next: Option<Box<NextRead>>,
    sent: bool,
    watched: bool,
    kind: ClaimKind,
) -> Result<(DeliveryOutcome, Row, Option<Unsettled>), Error> {
    Ok(match arrival {
        Arrival::Arrived { input, .. } if sent || watched => (
            DeliveryOutcome::Started(input),
            Row::Delete,
            Some(Unsettled::Started),
        ),
        Arrival::Retry { .. } if sent => (DeliveryOutcome::Queued, Row::Requeue, None),
        Arrival::Refused { .. } if sent => (
            DeliveryOutcome::Rejected,
            Row::Delete,
            Some(Unsettled::Refused),
        ),
        Arrival::Refused { .. }
        | Arrival::NoProof {
            cause: NoProofCause::ServerGone | NoProofCause::UnknownConversation,
            ..
        } if sent || watched => (
            DeliveryOutcome::Rejected,
            Row::Delete,
            Some(Unsettled::Unproved),
        ),
        Arrival::NoProof { .. } if sent || watched => (
            DeliveryOutcome::Rejected,
            Row::Keep {
                turn: None,
                replied: false,
                next,
            },
            None,
        ),
        Arrival::Pending { turn } if sent => (
            DeliveryOutcome::Dispatching,
            Row::Keep {
                turn,
                replied: kind == ClaimKind::Dispatch,
                next,
            },
            None,
        ),
        Arrival::Pending { .. } if watched => (
            DeliveryOutcome::Rejected,
            Row::Keep {
                turn: None,
                replied: false,
                next,
            },
            None,
        ),
        _ => return Err(Error::Conflict),
    })
}

/// Clears the claim of the message's outbox row and sets when it is due next, keeping what a
/// read hands the next one when it says.
fn update_row(
    tx: &WriteTransaction<'_>,
    claim: &DeliveryClaim,
    due_at_ms: i64,
    retry_count: u8,
    turn: Option<&TurnId>,
    next: Option<&NextRead>,
) -> Result<(), Error> {
    let reply = next.and_then(|next| next.reply.as_ref());
    let data = reply
        .and_then(|reply| reply.data.as_ref())
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Internal)?;
    tx.execute(
        "UPDATE outbox SET claim_kind=NULL,due_at_ms=?2,retry_count=?3,turn_id=coalesce(?4,turn_id),
            reply_code=CASE WHEN ?5 THEN ?6 ELSE reply_code END,
            reply_data=CASE WHEN ?5 THEN ?7 ELSE reply_data END,
            read_head=CASE WHEN ?5 THEN ?8 ELSE read_head END,
            read_cursor=CASE WHEN ?5 THEN ?9 ELSE read_cursor END,
            read_complete=CASE WHEN ?5 THEN ?10 ELSE read_complete END,
            read_part=CASE WHEN ?5 THEN ?11 ELSE read_part END,
            read_items=CASE WHEN ?5 THEN ?12 ELSE read_items END,
            read_page=CASE WHEN ?5 THEN ?13 ELSE read_page END
         WHERE delivery_id=?1",
        params![
            claim.delivery_id.as_str(),
            due_at_ms,
            retry_count,
            turn.map(TurnId::as_str),
            next.is_some(),
            reply.map(|reply| reply.code),
            data,
            next.and_then(|next| next.head.as_deref()),
            next.and_then(|next| next.cursor.as_deref()),
            next.is_some_and(|next| next.complete),
            next.and_then(|next| next.part.as_deref()),
            next.and_then(|next| next.items.as_deref()),
            next.and_then(|next| next.page)
        ],
    )?;
    Ok(())
}

/// Moves the recovery, batch, action or answer that waits on the message.
fn settle_owner(
    tx: &mut WriteTransaction<'_>,
    claim: &DeliveryClaim,
    stored: &Delivery,
    settled: Settled<'_>,
    terminal_answer: bool,
    now: i64,
) -> Result<(), Error> {
    if let Some(guard) = readiness::read_guard(tx, &claim.delivery_id)? {
        apply_outcome(
            tx,
            &claim.target,
            &stored.receipt.submission_id,
            &guard,
            settled,
            now,
        )?;
    }
    if stored.operation == agent_questions::OPERATION {
        agent_questions::advance(
            tx,
            claim.target.target(),
            &claim.delivery_id,
            settled,
            terminal_answer,
        )?;
    }
    Ok(())
}
