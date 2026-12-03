//! The service's own read of a handed-over prompt, which settles a lease its plugin did not
//! report: the prompt's row proves it arrived, in the turn the plugin reported for that row.

use reviewq_protocol::ids::{InputId, SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, OptionalExtension, params};

use super::{LeaseOffer, PollingLeaseState, close, read};
use crate::Error;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::PromptRecord;
use crate::rows::parse;
use crate::sessions::arrival::{Arrival, ArrivedCause, ArrivedInput, NoProofCause, SettleRead};
use crate::sessions::delivery;
use crate::sessions::{DeliveryClaim, DeliveryObservation, DeliveryWork, NextRead};

/// Keeps the turn the plugin of `session` reported for its prompt `item` with the session's
/// authorized lease, so the turn of the lease's own prompt is known after a later prompt.
pub(in crate::sessions) fn record_prompt_turn(
    db: &Connection,
    session: &SessionKey,
    item: &InputId,
    turn: &TurnId,
) -> Result<(), Error> {
    // The open-lease condition lets SQLite use the partial index `polling_leases_one_open`.
    db.prepare_cached(
        "UPDATE polling_leases
         SET prompt_turns=json_insert(coalesce(prompt_turns,'[]'),'$[#]',json_array(?2,?3))
         WHERE session_key=?1 AND state IN ('offered','authorized') AND state='authorized'
           AND NOT EXISTS (SELECT 1 FROM json_each(polling_leases.prompt_turns) j
                           WHERE json_extract(j.value,'$[0]')=?2)",
    )?
    .execute(params![session.as_str(), item.as_str(), turn.as_str()])?;
    Ok(())
}

/// Settles the authorized lease `offer` by what the service read of its transcript: its row
/// arrived; a person's removal rejects it without proof; otherwise, or when the read failed, it
/// waits, read again at the paced reads' next time.
pub(super) fn settle_read(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    record: Result<PromptRecord, Error>,
    now: i64,
) -> Result<(), Error> {
    let observation = match record {
        Ok(PromptRecord::Row(input)) => match row_arrival(tx, &lead, &offer, input, false)? {
            Some(arrival) => arrival,
            None => return read_later(tx, &offer, now),
        },
        Ok(PromptRecord::Removed) => Arrival::NoProof {
            cause: NoProofCause::Removed,
            reply: None,
        },
        Ok(PromptRecord::Queued | PromptRecord::Absent) | Err(_) => {
            return read_later(tx, &offer, now);
        }
    };
    let send = read(tx, lead, &offer)?;
    let started = matches!(observation, Arrival::Arrived { .. });
    delivery::finish(tx, send.claim, DeliveryObservation::Arrival(observation))?;
    if started {
        close(tx, &offer, PollingLeaseState::Started)?;
    }
    Ok(())
}

/// Settles the lease `offer` of a message rejected without proof by what the service read of
/// its transcript: its row makes it arrived after all. Otherwise its watch ends once the
/// session's `next` message is ready, or when the person took the prompt back; until then it
/// is read again at the paced reads' next time. A row whose turn the plugin has not reported
/// waits for it, unless the next message is ready: the row's own turn then stands.
pub(super) fn settle_watched(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    record: Result<PromptRecord, Error>,
    next: bool,
    now: i64,
) -> Result<(), Error> {
    let removed = matches!(record, Ok(PromptRecord::Removed));
    let arrival = match record {
        Ok(PromptRecord::Row(input)) => match row_arrival(tx, &lead, &offer, input, next)? {
            Some(arrival) => Some(arrival),
            None => return read_later(tx, &offer, now),
        },
        _ => None,
    };
    if arrival.is_none() && !next && !removed {
        return read_later(tx, &offer, now);
    }
    let send = read(tx, lead, &offer)?;
    let claim = reconcile_claim(tx, &offer, send.claim)?;
    match arrival {
        Some(arrival) => {
            delivery::finish(tx, claim, DeliveryObservation::Arrival(arrival))?;
            close(tx, &offer, PollingLeaseState::Started)
        }
        None => {
            delivery::end_watch(tx, claim)?;
            close(tx, &offer, PollingLeaseState::Dropped)
        }
    }
}

/// The arrival a prompt's row found by the service proves, in the turn the plugin reported for
/// that row: a row in the transcript names no turn, and the workflow waits for the end of the
/// turn the plugin reports. The plugin reports its latest prompt's turn, which the lease keeps
/// for each of its prompts. `None` while no report names the row's turn, to be read again;
/// once no report can come, as when the agent's process is proven gone, `settled` lets the
/// row's own turn, `input`'s, stand.
pub(super) fn row_arrival(
    db: &Connection,
    lead: &LeadTarget,
    offer: &LeaseOffer,
    mut input: ArrivedInput,
    settled: bool,
) -> Result<Option<Arrival>, Error> {
    let reported = match &input.entry_id {
        Some(entry) => db
            .query_row(
                "SELECT coalesce(
                    (SELECT latest_user_turn_id FROM session_presence
                     WHERE session_key=?1 AND latest_user_item_id=?2),
                    (SELECT json_extract(j.value,'$[1]')
                     FROM polling_leases c, json_each(c.prompt_turns) j
                     WHERE c.delivery_id=?3 AND c.fence=?4 AND json_extract(j.value,'$[0]')=?2))",
                params![
                    lead.session_key().as_str(),
                    entry.as_str(),
                    offer.id.as_str(),
                    offer.fence.as_sqlite_integer()
                ],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten(),
        None => None,
    };
    match reported {
        Some(turn) => input.turn_id = parse(&turn)?,
        None if !settled => return Ok(None),
        None => {}
    }
    Ok(Some(Arrival::Arrived {
        input,
        cause: ArrivedCause::Row,
    }))
}

/// Puts off the next read of an undecided lease by the paced reads' step, 1 s doubling to 64 s.
pub(super) fn read_later(
    tx: &WriteTransaction<'_>,
    offer: &LeaseOffer,
    now: i64,
) -> Result<(), Error> {
    tx.execute(
        "UPDATE outbox SET retry_count=min(retry_count+1,7),
            due_at_ms=?3+(1000<<min(retry_count,6))
         WHERE delivery_id=?1 AND fence=?2",
        params![offer.id.as_str(), offer.fence.as_sqlite_integer(), now],
    )?;
    Ok(())
}

/// Gives the lease's open claim of a message rejected without proof back as a read, which
/// may settle it late.
pub(super) fn reconcile_claim(
    tx: &WriteTransaction<'_>,
    offer: &LeaseOffer,
    mut claim: DeliveryClaim,
) -> Result<DeliveryClaim, Error> {
    let changed = tx.execute(
        "UPDATE outbox SET claim_kind='reconcile' WHERE delivery_id=?1 AND fence=?2 AND claim_kind IS NULL",
        params![offer.id.as_str(), offer.fence.as_sqlite_integer()],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    claim.work = DeliveryWork::Reconcile(SettleRead {
        turn: None,
        server: None,
        watching: true,
        latest_only: false,
        written_at_ms: None,
        next: NextRead::default(),
    });
    Ok(claim)
}
