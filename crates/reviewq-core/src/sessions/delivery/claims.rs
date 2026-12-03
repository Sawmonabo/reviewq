//! Claiming a due message for one attempt, and the check right before the agent is called.

use reviewq_protocol::ids::DeliveryId;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::outcome::{Settled, first_look_end};
use super::{
    CLAIM_MS, ClaimKind, DeliveryClaim, DeliveryState, DeliveryWork, SCHEDULE_FROM, by_id,
    dispatch_work, emit_delivery, matching_claim, outcome, registered_lead, send_authorized,
};
use crate::Error;
use crate::sessions::arrival::SettleRead;
use crate::sessions::questions::agent_questions;
use crate::sessions::readiness;
use crate::sessions::session_state::sends_directly;

/// Claims the message for one attempt when it is still in `expected`, one of
/// `DeliveryState::PENDING` or a watched `Rejected`, and due.
pub(in crate::sessions) fn claim(
    tx: &mut WriteTransaction<'_>,
    delivery_id: DeliveryId,
    expected: DeliveryState,
) -> Result<Option<DeliveryClaim>, Error> {
    let Some(delivery) = by_id(tx, &delivery_id)? else {
        return Ok(None);
    };
    let prior = expected.as_str();
    let time = unix_millis().ok_or(Error::Internal)?;
    if delivery.receipt.outcome.state() != expected
        || delivery.due_at_ms.is_none_or(|due| due > time)
    {
        return Ok(None);
    }
    let target = registered_lead(tx, &delivery)?;
    let address = format!("SELECT 1 {} AND o.delivery_id=?2", SCHEDULE_FROM.as_str());
    if tx
        .prepare_cached(&address)?
        .query_row(
            params![
                target.binding().identity().provider().as_str(),
                delivery_id.as_str()
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_none()
    {
        return Ok(None);
    }
    let (kind, state, work) = match expected {
        DeliveryState::Queued => {
            let guard = readiness::read_guard(tx, &delivery_id)?;
            let authorized =
                readiness::workflow_authorized(tx, &target, &delivery, guard.as_ref())?;
            if !authorized {
                tx.execute(
                    "UPDATE messages SET state='rejected', updated_at_ms=max(updated_at_ms, ?2)
                     WHERE message_id=?1 AND state='queued'",
                    params![delivery_id.as_str(), time],
                )?;
                tx.touch(crate::sessions::DELIVERY);
                tx.execute(
                    "DELETE FROM outbox WHERE delivery_id=?1",
                    [delivery_id.as_str()],
                )?;
                if let Some(guard) = &guard {
                    outcome::apply_outcome(
                        tx,
                        &target,
                        &delivery.receipt.submission_id,
                        guard,
                        Settled::Refused,
                        time,
                    )?;
                }
                if delivery.operation == agent_questions::OPERATION {
                    agent_questions::advance(
                        tx,
                        target.target(),
                        &delivery_id,
                        Settled::Refused,
                        false,
                    )?;
                }
                emit_delivery(tx, target.target())?;
                return Ok(None);
            }
            (
                ClaimKind::Dispatch,
                DeliveryState::Dispatching.as_str(),
                dispatch_work(tx, &delivery, target.target())?,
            )
        }
        // An attempt ReviewQ sends itself that was cut off before its send was authorized sent
        // nothing, as after a restart, so it is dispatched again rather than read back.
        DeliveryState::Dispatching
            if sends_directly(tx, target.session_key().as_str())?
                && !send_authorized(tx, &delivery_id)? =>
        {
            (
                ClaimKind::Dispatch,
                prior,
                dispatch_work(tx, &delivery, target.target())?,
            )
        }
        // A sent message is read by the arrival rule; a rejected one only while it is watched.
        DeliveryState::Dispatching | DeliveryState::Rejected
            if expected == DeliveryState::Dispatching || delivery.watched =>
        {
            (
                ClaimKind::Reconcile,
                prior,
                DeliveryWork::Reconcile(SettleRead {
                    turn: delivery.turn.clone(),
                    server: delivery.server.clone(),
                    watching: delivery.watched,
                    latest_only: expected == DeliveryState::Dispatching
                        && time < first_look_end(&delivery),
                    // A message sent by an earlier build has no send time; it was written
                    // after it was created.
                    written_at_ms: delivery.sent_at_ms.or(Some(delivery.receipt.created_at_ms)),
                    next: delivery.next.clone(),
                }),
            )
        }
        // A rejected message whose watch ended is no longer claimed.
        DeliveryState::Dispatching | DeliveryState::Rejected => return Ok(None),
        // Only a pending or watched message is claimed.
        DeliveryState::Started => return Err(Error::Internal),
    };
    let fence = delivery.fence.checked_add(1).ok_or(Error::Internal)?;
    let changed = tx.execute(
        "UPDATE outbox SET fence=?3, claim_kind=?4, due_at_ms=?5,
           sent_fence=CASE WHEN ?4='dispatch' THEN NULL ELSE sent_fence END
         WHERE delivery_id=?1 AND fence=?2",
        params![
            delivery_id.as_str(),
            delivery.fence.as_sqlite_integer(),
            fence.as_sqlite_integer(),
            kind.label(),
            time.saturating_add(CLAIM_MS),
        ],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    if state != prior {
        tx.execute(
            "UPDATE messages SET state=?2, updated_at_ms=max(updated_at_ms, ?3) WHERE message_id=?1",
            params![delivery_id.as_str(), state, time],
        )?;
        emit_delivery(tx, target.target())?;
    }
    Ok(Some(DeliveryClaim {
        delivery_id,
        fence,
        target,
        purpose: delivery.purpose,
        work,
    }))
}

pub(in crate::sessions) fn authorize_dispatch(
    connection: &Connection,
    claim: DeliveryClaim,
) -> Result<(), Error> {
    let DeliveryWork::Dispatch { workflow, .. } = &claim.work else {
        return Err(Error::Forbidden);
    };
    let stored = matching_claim(connection, &claim)?;
    let now = unix_millis().ok_or(Error::Internal)?;
    if stored.due_at_ms.is_none_or(|deadline| deadline <= now) {
        return Err(Error::Conflict);
    }
    if !readiness::workflow_authorized(connection, &claim.target, &stored, workflow.as_deref())? {
        return Err(Error::Forbidden);
    }
    if claim.work != dispatch_work(connection, &stored, claim.target.target())? {
        return Err(Error::Conflict);
    }
    Ok(())
}
