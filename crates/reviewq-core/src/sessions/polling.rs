//! Polling leases: an agent that fetches its messages takes one due message on a lease,
//! proves it is about to send it, and reports how the send ended.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::ids::numbers::DeliveryFence;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::providers::agents::provider::TranscriptAnchor;
use crate::providers::agents::services::Polling;
use crate::rows::parse;
use crate::sessions::delivery;
use crate::sessions::identity::LeadTarget;
use crate::sessions::linking::allow_target;
use crate::sessions::readiness::ReadyWorkflow;
use crate::sessions::{
    DeliveryClaim, DeliveryObservation, DeliveryWork, ObservedInput, RecoverableDeliveryState,
};
use crate::transcripts::FilePosition;
use crate::{Core, Error};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeaseOffer {
    pub id: DeliveryId,
    pub fence: DeliveryFence,
    pub generation: String,
}

#[derive(Clone, Debug)]
pub struct LeaseSend {
    pub claim: DeliveryClaim,
    pub anchor: Option<TranscriptAnchor>,
    pub ready: Option<ReadyWorkflow>,
}

pub enum LeaseAck {
    Deferred,
    Dropped,
    Started(ObservedInput),
}

pub enum LeaseOutcome {
    Deferred,
    Dropped,
    Started {
        anchor: TranscriptAnchor,
        input: ObservedInput,
    },
    Uncertain,
}

impl Polling for Core {
    fn offer_claude_delivery(
        &self,
        lead: LeadTarget,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<crate::sessions::LeaseOffer>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| offer(tx, lead, generation))
                .await
        })
    }

    fn claude_delivery(
        &self,
        lead: LeadTarget,
        offer: crate::sessions::LeaseOffer,
    ) -> BoxFuture<'_, Result<crate::sessions::LeaseSend, Error>> {
        Box::pin(async move { self.store().read(move |db| read(db, lead, &offer)).await })
    }

    fn authorize_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: crate::sessions::LeaseOffer,
        anchor: crate::providers::agents::provider::TranscriptAnchor,
        checked_workflow: Option<crate::sessions::readiness::ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<crate::sessions::DeliveryClaim, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| authorize(tx, lead, offer, anchor, checked_workflow))
                .await
        })
    }

    fn replay_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: crate::sessions::LeaseOffer,
        outcome: crate::sessions::LeaseAck,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| replay(db, lead, offer, outcome))
                .await
        })
    }

    fn finish_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: crate::sessions::LeaseOffer,
        result: crate::sessions::LeaseOutcome,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| finish(tx, lead, offer, result))
                .await
        })
    }
}

pub(in crate::sessions) fn offer(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    generation: String,
) -> Result<Option<LeaseOffer>, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    let key = lead.session_key().as_str();
    if let Some((id, fence, prior, authorized, expired, state)) = tx
        .query_row(
            "SELECT c.delivery_id,c.fence,c.generation,c.authorized_at_ms IS NOT NULL,
                o.due_at_ms<=?2,m.state
         FROM claude_deliveries c JOIN outbox o USING(delivery_id)
         JOIN messages m ON m.message_id=c.delivery_id
         WHERE c.session_key=?1 AND c.finished_kind IS NULL",
            params![key, now],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?
    {
        let offer = LeaseOffer {
            id: parse(&id)?,
            fence: fence.try_into().map_err(|_| Error::Internal)?,
            generation: prior,
        };
        if expired && state == "dispatching" {
            let result = if authorized {
                LeaseOutcome::Uncertain
            } else {
                LeaseOutcome::Deferred
            };
            finish(tx, lead, offer, result)?;
            return Ok(None);
        }
        if !authorized && offer.generation == generation && fresh(tx, &lead, &generation)?.0 {
            return Ok(Some(offer));
        }
        return Ok(None);
    }
    let (idle, ready) = fresh(tx, &lead, &generation)?;
    if !idle {
        return Ok(None);
    }
    let query = format!(
        "SELECT m.message_id,m.purpose {} AND m.run_id=?2 AND m.session_key=?3
         AND m.state='queued' AND o.due_at_ms<=?4 ORDER BY o.due_at_ms,o.delivery_id LIMIT 1",
        delivery::SCHEDULE_FROM,
    );
    let next = tx
        .query_row(
            &query,
            params!["claude", lead.run_id().as_str(), key, now],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((id, purpose)) = next else {
        return Ok(None);
    };
    if ready.is_none() && matches!(purpose.as_str(), "publication" | "thread_followup") {
        return Ok(None);
    }
    let Some(claim) = delivery::claim(tx, parse(&id)?, RecoverableDeliveryState::Queued)? else {
        return Ok(None);
    };
    tx.execute(
        "INSERT INTO claude_deliveries(delivery_id,session_key,fence,generation)
         VALUES(?1,?2,?3,?4)",
        params![id, key, claim.fence.as_sqlite_integer(), generation],
    )?;
    Ok(Some(LeaseOffer {
        id: claim.delivery_id,
        fence: claim.fence,
        generation,
    }))
}

pub(in crate::sessions) fn read(
    db: &Connection,
    lead: LeadTarget,
    offer: &LeaseOffer,
) -> Result<LeaseSend, Error> {
    allow_target(
        db,
        &Actor::agent_session(lead.binding().identity().clone()),
        &lead,
    )?;
    let anchor = db
        .query_row(
            "SELECT anchor_generation,anchor_offset,anchor_digest FROM claude_deliveries
         WHERE delivery_id=?1 AND session_key=?2 AND fence=?3 AND generation=?4 AND finished_kind IS NULL",
            params![
                offer.id.as_str(),
                lead.session_key().as_str(),
                offer.fence.as_sqlite_integer(),
                offer.generation
            ],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::Conflict)?;
    let anchor = match anchor {
        (Some(source_generation), Some(offset), Some(witness)) => Some(TranscriptAnchor {
            source_generation,
            file: FilePosition {
                offset: offset.try_into().map_err(|_| Error::Internal)?,
                high_water: offset.try_into().map_err(|_| Error::Internal)?,
                witness: witness.try_into().map_err(|_| Error::Internal)?,
            },
        }),
        (None, None, None) => None,
        _ => return Err(Error::Internal),
    };
    let ready = fresh(db, &lead, &offer.generation)?.1;
    let claim = delivery::existing_dispatch(db, offer.id.clone(), offer.fence, lead)?;
    Ok(LeaseSend {
        claim,
        anchor,
        ready,
    })
}

pub(in crate::sessions) fn authorize(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    anchor: TranscriptAnchor,
    checked: Option<ReadyWorkflow>,
) -> Result<DeliveryClaim, Error> {
    let db = &**tx;
    let send = read(db, lead.clone(), &offer)?;
    if send.anchor.is_some() || !fresh(db, &lead, &offer.generation)?.0 {
        return Err(Error::Conflict);
    }
    if let DeliveryWork::Dispatch {
        workflow: Some(guard),
        ..
    } = &send.claim.work
        && (checked.as_ref() != Some(&guard.ready) || checked != send.ready)
    {
        return Err(Error::Conflict);
    }
    delivery::authorize_dispatch(db, send.claim.clone())?;
    if anchor.file.offset != anchor.file.high_water {
        return Err(Error::InvalidRequest);
    }
    let changed = db.execute(
        "UPDATE claude_deliveries SET
            authorized_at_ms=?2,anchor_generation=?3,anchor_offset=?4,anchor_digest=?5
         WHERE delivery_id=?1 AND fence=?6 AND authorized_at_ms IS NULL AND finished_kind IS NULL",
        params![
            offer.id.as_str(),
            unix_millis().ok_or(Error::Internal)?,
            anchor.source_generation,
            i64::try_from(anchor.file.offset).map_err(|_| Error::InvalidRequest)?,
            anchor.file.witness.as_slice(),
            offer.fence.as_sqlite_integer()
        ],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    Ok(send.claim)
}

pub(in crate::sessions) fn finish(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    result: LeaseOutcome,
) -> Result<(), Error> {
    let send = read(tx, lead, &offer)?;
    let (observation, finished) = match result {
        LeaseOutcome::Deferred if send.anchor.is_none() => {
            (DeliveryObservation::NotSubmitted, Some("deferred"))
        }
        LeaseOutcome::Dropped if send.anchor.is_some() => {
            (DeliveryObservation::NotSubmitted, Some("dropped"))
        }
        LeaseOutcome::Started { anchor, input } if send.anchor.as_ref() == Some(&anchor) => (
            DeliveryObservation::Started {
                delivery_id: offer.id.clone(),
                input,
            },
            Some("started"),
        ),
        LeaseOutcome::Uncertain if send.anchor.is_some() => (DeliveryObservation::Uncertain, None),
        _ => return Err(Error::Conflict),
    };
    let state: String = tx.query_row(
        "SELECT state FROM messages WHERE message_id=?1",
        [offer.id.as_str()],
        |row| row.get(0),
    )?;
    let mut claim = send.claim;
    let confirmed_late_drop = state == "uncertain" && finished == Some("dropped");
    if state == "uncertain" {
        if finished.is_none() {
            return Ok(());
        }
        if !confirmed_late_drop && !matches!(observation, DeliveryObservation::Started { .. }) {
            return Err(Error::Conflict);
        }
        let changed = tx.execute(
            "UPDATE outbox SET claim_kind='reconcile' WHERE delivery_id=?1 AND fence=?2 AND claim_kind IS NULL",
            params![offer.id.as_str(),offer.fence.as_sqlite_integer()],
        )?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        claim.work = DeliveryWork::Reconcile {
            cursor: None,
            latest_only: false,
        };
    }
    if confirmed_late_drop {
        delivery::finish_claude_drop(tx, claim)?;
    } else {
        delivery::finish(tx, claim, observation)?;
    }
    if let Some(finished) = finished {
        tx.execute(
            "UPDATE claude_deliveries SET finished_kind=?3 WHERE delivery_id=?1 AND fence=?2",
            params![offer.id.as_str(), offer.fence.as_sqlite_integer(), finished],
        )?;
    }
    Ok(())
}

pub(in crate::sessions) fn replay(
    db: &Connection,
    lead: LeadTarget,
    offer: LeaseOffer,
    outcome: LeaseAck,
) -> Result<bool, Error> {
    allow_target(
        db,
        &Actor::agent_session(lead.binding().identity().clone()),
        &lead,
    )?;
    let previous = db.query_row(
        "SELECT c.finished_kind,m.native_turn_id,m.native_input_id
         FROM claude_deliveries c JOIN messages m ON m.message_id=c.delivery_id
         WHERE c.delivery_id=?1 AND c.fence=?2 AND c.generation=?3 AND c.session_key=?4 AND m.run_id=?5",
        params![offer.id.as_str(),offer.fence.as_sqlite_integer(),offer.generation,lead.session_key().as_str(),lead.run_id().as_str()],
        |row| Ok((row.get::<_, Option<String>>(0)?,row.get::<_, Option<String>>(1)?,row.get::<_, Option<String>>(2)?)),
    ).optional()?;
    let Some((Some(kind), turn, input)) = previous else {
        return Ok(false);
    };
    let same = match outcome {
        LeaseAck::Deferred => kind == "deferred",
        LeaseAck::Dropped => kind == "dropped",
        LeaseAck::Started(value) => {
            kind == "started"
                && turn.as_deref() == Some(value.turn_id.as_str())
                && input.as_deref() == Some(value.entry_id.as_str())
        }
    };
    if !same {
        return Err(Error::Conflict);
    }
    Ok(true)
}

pub(crate) fn fresh(
    db: &Connection,
    lead: &LeadTarget,
    generation: &str,
) -> Result<(bool, Option<ReadyWorkflow>), Error> {
    let value = db.query_row(
        "SELECT s.host_activity='idle' AND s.host_questions=0,c.model,c.effort,c.latest_prompt_id,
                c.latest_prompt_turn_id
         FROM claude_companions c JOIN sessions s USING(session_key)
         WHERE c.session_key=?1 AND c.generation=?2 AND reviewq_companion_live(c.seen_at_ms) AND s.run_id=?3",
        params![lead.session_key().as_str(),generation,lead.run_id().as_str()],
        |row| Ok((row.get::<_, Option<bool>>(0)?,row.get::<_, Option<String>>(1)?,row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,row.get::<_, Option<String>>(4)?)),
    ).optional()?;
    let Some((Some(true), model, effort, prompt, turn)) = value else {
        return Ok((false, None));
    };
    if let (Some(model), Some(effort), Some(prompt), Some(turn)) = (model, effort, prompt, turn) {
        return Ok((
            true,
            Some(ReadyWorkflow {
                model,
                effort,
                latest_user_entry_id: Some(parse(&prompt)?),
                latest_user_turn_id: Some(parse(&turn)?),
            }),
        ));
    }
    Ok((true, None))
}
