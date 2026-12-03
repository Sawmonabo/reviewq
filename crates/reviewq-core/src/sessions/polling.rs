//! Polling leases: an agent that fetches its messages takes one due message on a lease,
//! proves it is about to send it, and reports how the send ended. The arrival rule settles a
//! lease its plugin cannot report: a reloaded plugin's next offer reads the transcript, and a
//! pass over leases whose plugin is gone asks whether the agent's process ended.

use std::fmt::Write as _;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::ids::numbers::DeliveryFence;
use reviewq_protocol::labelled;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{PolledSend, PromptRecord, TranscriptAnchor};
use crate::providers::agents::services::Polling;
use crate::rows::parse;
use crate::sessions::arrival::{Arrival, ArrivedCause, ArrivedInput, NoProofCause};
use crate::sessions::delivery;
use crate::sessions::linking::allow_target;
use crate::sessions::readiness::ReadyWorkflow;
use crate::sessions::{
    DeliveryClaim, DeliveryObservation, DeliveryState, DeliveryWork, MessageBody, ObservedInput,
};
use crate::transcripts::{FilePosition, TranscriptSession};
use crate::{Core, Error};

pub use unattended::settle_unattended;

mod unattended;

labelled!(
    /// M3: how far one polling lease got. An offered lease is authorized once the agent proves
    /// it is about to send; it finishes started, deferred (only from offered) or dropped (only
    /// from authorized). An authorized lease stays open while its message is delivered, and
    /// while it is rejected without proof, until the session's next message is offered; it
    /// then ends dropped.
    PollingLeaseState {
        Offered => "offered",
        Authorized => "authorized",
        Started => "started",
        Deferred => "deferred",
        Dropped => "dropped",
    }
);

impl PollingLeaseState {
    /// The states of a lease that is not finished; a session holds at most one.
    pub const OPEN: &'static [Self] = &[Self::Offered, Self::Authorized];
}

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
    Started(ObservedInput),
}

/// What an offer pass found: the offer, or a lease a reloaded plugin cannot report, which the
/// transcript must settle first.
enum Offered {
    Offer(Option<LeaseOffer>),
    Read(Box<LeaseRead>),
}

/// A lease whose hand-over the transcript settles: its offer, the anchor and the message.
struct LeaseRead {
    offer: LeaseOffer,
    anchor: TranscriptAnchor,
    body: MessageBody,
}

/// The message a polling agent's plugin hands over, as the lead reads it: its text, the
/// sentence that names the report it refers to, and the settings an automatic message needs.
pub struct PolledMessage {
    pub text: MessageBody,
    pub report_context: Option<String>,
    pub settings: Option<ReadyWorkflow>,
}

impl Polling for Core {
    fn offer(
        &self,
        lead: LeadTarget,
        session: TranscriptSession,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<LeaseOffer>, Error>> {
        Box::pin(async move {
            let (target, current) = (lead.clone(), generation.clone());
            let offered = self
                .store()
                .write(move |tx| offer(tx, target, current, None))
                .await?;
            let read = match offered {
                Offered::Offer(offer) => return Ok(offer),
                Offered::Read(read) => read,
            };
            let record = polled_send(self, &lead)?
                .find_prompt(session, read.anchor, read.body)
                .await?;
            let settled = Some((read.offer, record));
            match self
                .store()
                .write(move |tx| offer(tx, lead, generation, settled))
                .await?
            {
                Offered::Offer(offer) => Ok(offer),
                Offered::Read(_) => Ok(None),
            }
        })
    }

    fn lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
    ) -> BoxFuture<'_, Result<LeaseSend, Error>> {
        Box::pin(async move { self.store().read(move |db| read(db, lead, &offer)).await })
    }

    fn authorize_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        anchor: TranscriptAnchor,
        checked: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| authorize(tx, lead, offer, anchor, checked))
                .await
        })
    }

    fn authorize<'a>(
        &'a self,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
    ) -> BoxFuture<'a, Result<PolledMessage, Error>> {
        Box::pin(async move {
            let pending = self.lease(lead.clone(), offer.clone()).await?;
            if pending.anchor.is_some() {
                return Err(Error::Conflict);
            }
            let DeliveryWork::Dispatch { workflow, .. } = &pending.claim.work else {
                return Err(Error::Conflict);
            };
            let ready = if let Some(guard) = workflow {
                let current = pending.ready.ok_or(Error::Unavailable)?;
                if current != guard.ready {
                    return Err(Error::StaleRevision);
                }
                self.sessions()
                    .verify_source(&pending.claim, guard, false)
                    .await?;
                Some(current)
            } else {
                None
            };
            let anchor = polled_send(self, &lead)?.anchor(session).await?;
            let claim = self.authorize_lease(lead, offer, anchor, ready).await?;
            let DeliveryWork::Dispatch {
                text,
                report_ref,
                workflow,
                ..
            } = claim.work
            else {
                return Err(Error::Conflict);
            };
            let report_context = report_ref.map(|reference| {
                let mut context = format!(
                    "ReviewQ feedback refers to accepted report receipt {} (SHA-256 {}).",
                    reference.receipt_id, reference.report_hash
                );
                if let Some(quote) = reference.quote {
                    let _ = write!(
                        context,
                        "\nExact displayed source quote at Unicode offset {}:\n{}",
                        quote.offset(),
                        quote.text().as_str()
                    );
                }
                context
            });
            Ok(PolledMessage {
                text,
                report_context,
                settings: workflow.map(|guard| guard.ready),
            })
        })
    }

    fn replay_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        ack: LeaseAck,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| replay(db, lead, offer, ack))
                .await
        })
    }

    fn finish(
        &self,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
        outcome: LeaseOutcome,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let anchor = if let LeaseOutcome::Started(input) = &outcome {
                let pending = self.lease(lead.clone(), offer.clone()).await?;
                let anchor = pending.anchor.ok_or(Error::Conflict)?;
                let DeliveryWork::Dispatch { text, .. } = pending.claim.work else {
                    return Err(Error::Conflict);
                };
                polled_send(self, &lead)?
                    .confirm_prompt(session, anchor.clone(), input.entry_id.clone(), text)
                    .await?;
                Some(anchor)
            } else {
                None
            };
            self.store()
                .write(move |tx| finish(tx, lead, offer, outcome, anchor))
                .await
        })
    }
}

/// Whether `lead`'s presence of `generation` is live with the session idle and no question
/// open, and the settings of its last turn when all of them are known.
pub fn fresh(
    db: &Connection,
    lead: &LeadTarget,
    generation: &str,
) -> Result<(bool, Option<ReadyWorkflow>), Error> {
    let value = db.query_row(
        "SELECT s.state='idle' AND s.questions_pending=0,c.model,c.effort,c.latest_user_item_id,
                c.latest_user_turn_id
         FROM session_presence c JOIN sessions s USING(session_key)
         WHERE c.session_key=?1 AND c.generation=?2 AND reviewq_presence_live(c.seen_at_ms) AND s.run_id=?3",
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

fn offer(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    generation: String,
    read_back: Option<(LeaseOffer, PromptRecord)>,
) -> Result<Offered, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    let key = lead.session_key().as_str();
    if let Some((id, fence, prior, authorized, expired, state, held)) = tx
        .query_row(
            "SELECT c.delivery_id,c.fence,c.generation,c.state='authorized',
                o.due_at_ms<=?2,m.state,m.outcome_detail IS ?3
         FROM polling_leases c JOIN outbox o USING(delivery_id)
         JOIN messages m ON m.message_id=c.delivery_id
         WHERE c.session_key=?1 AND c.state IN ('offered','authorized')",
            params![key, now, delivery::HELD],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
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
        if state == "rejected" {
            // Rejected without proof: watched until the session's next message is offered.
            if !next_ready(tx, &lead, &generation, now)? {
                return Ok(Offered::Offer(None));
            }
            let send = read(tx, lead.clone(), &offer)?;
            reconcile_claim(tx, &offer, send.claim.clone())
                .and_then(|claim| delivery::end_watch(tx, claim))?;
            close(tx, &offer, PollingLeaseState::Dropped)?;
        } else if state == "dispatching" && authorized {
            if let Some((read_offer, record)) = read_back.filter(|(read, _)| *read == offer) {
                settle_read(tx, lead, read_offer, record, now)?;
                return Ok(Offered::Offer(None));
            }
            if expired && offer.generation != generation {
                // A reloaded plugin cannot report the hand-over its predecessor made.
                let send = read(tx, lead.clone(), &offer)?;
                let DeliveryWork::Dispatch { text, .. } = send.claim.work else {
                    return Err(Error::Conflict);
                };
                return Ok(Offered::Read(Box::new(LeaseRead {
                    offer,
                    anchor: send.anchor.ok_or(Error::Internal)?,
                    body: text,
                })));
            }
            if expired && !held {
                // Past its claim time the waiting message is drawn, as it was when this
                // lease's expiry marked it.
                tx.execute(
                    "UPDATE messages SET outcome_detail=?2 WHERE message_id=?1 AND state='dispatching'",
                    params![offer.id.as_str(), delivery::HELD],
                )?;
                delivery::emit_delivery(tx, lead.target())?;
            }
            return Ok(Offered::Offer(None));
        } else {
            if expired && state == "dispatching" {
                finish(tx, lead, offer, LeaseOutcome::Deferred, None)?;
                return Ok(Offered::Offer(None));
            }
            if !authorized && offer.generation == generation && fresh(tx, &lead, &generation)?.0 {
                return Ok(Offered::Offer(Some(offer)));
            }
            return Ok(Offered::Offer(None));
        }
    }
    let Some((id, _)) = next_message(tx, &lead, &generation, now)? else {
        return Ok(Offered::Offer(None));
    };
    let Some(claim) = delivery::claim(tx, parse(&id)?, DeliveryState::Queued)? else {
        return Ok(Offered::Offer(None));
    };
    tx.execute(
        "INSERT INTO polling_leases(delivery_id,session_key,fence,generation,state)
         VALUES(?1,?2,?3,?4,'offered')",
        params![id, key, claim.fence.as_sqlite_integer(), generation],
    )?;
    Ok(Offered::Offer(Some(LeaseOffer {
        id: claim.delivery_id,
        fence: claim.fence,
        generation,
    })))
}

/// The session's next queued message an offer to `generation` would hand over, with its
/// purpose, when the session is idle and the message is due.
fn next_message(
    db: &Connection,
    lead: &LeadTarget,
    generation: &str,
    now: i64,
) -> Result<Option<(String, String)>, Error> {
    let (idle, ready) = fresh(db, lead, generation)?;
    if !idle {
        return Ok(None);
    }
    let query = format!(
        "SELECT m.message_id,m.purpose {} AND m.run_id=?2 AND m.session_key=?3
         AND m.state='queued' AND o.due_at_ms<=?4 ORDER BY o.due_at_ms,o.delivery_id LIMIT 1",
        delivery::SCHEDULE_FROM.as_str(),
    );
    let next = db
        .query_row(
            &query,
            params![
                lead.binding().identity().provider().as_str(),
                lead.run_id().as_str(),
                lead.session_key().as_str(),
                now
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    Ok(next.filter(|(_, purpose)| {
        ready.is_some() || !matches!(purpose.as_str(), "publication" | "thread_followup")
    }))
}

/// Whether an offer to `generation` now would hand a next message over.
fn next_ready(
    db: &Connection,
    lead: &LeadTarget,
    generation: &str,
    now: i64,
) -> Result<bool, Error> {
    Ok(next_message(db, lead, generation, now)?.is_some())
}

/// Settles the authorized lease `offer` by what the service read of its transcript: its row
/// arrived; a person's removal rejects it without proof; otherwise it waits, read again at the
/// paced reads' next time.
fn settle_read(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    record: PromptRecord,
    now: i64,
) -> Result<(), Error> {
    let observation = match record {
        PromptRecord::Row(input) => match row_arrival(tx, &lead, input, false)? {
            Some(arrival) => arrival,
            None => return read_later(tx, &offer, now),
        },
        PromptRecord::Removed => Arrival::NoProof {
            cause: NoProofCause::Removed,
            reply: None,
        },
        PromptRecord::Queued | PromptRecord::Absent => return read_later(tx, &offer, now),
    };
    let send = read(tx, lead, &offer)?;
    let started = matches!(observation, Arrival::Arrived { .. });
    delivery::finish(tx, send.claim, DeliveryObservation::Arrival(observation))?;
    if started {
        close(tx, &offer, PollingLeaseState::Started)?;
    }
    Ok(())
}

/// The arrival a prompt's row found by the service proves, in the turn the plugin reported for
/// that row: a row in the transcript names no turn, and the workflow waits for the end of the
/// turn the plugin reports. `None` while the plugin has not named it yet, to be read again;
/// once the agent's process is proven `gone` no report can come, and the row's own turn,
/// `input`'s, stands.
fn row_arrival(
    db: &Connection,
    lead: &LeadTarget,
    mut input: ArrivedInput,
    gone: bool,
) -> Result<Option<Arrival>, Error> {
    let reported = match &input.entry_id {
        Some(entry) => db
            .query_row(
                "SELECT latest_user_turn_id FROM session_presence
                 WHERE session_key=?1 AND latest_user_item_id=?2
                   AND latest_user_turn_id IS NOT NULL",
                params![lead.session_key().as_str(), entry.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()?,
        None => None,
    };
    match reported {
        Some(turn) => input.turn_id = parse(&turn)?,
        None if !gone => return Ok(None),
        None => {}
    }
    Ok(Some(Arrival::Arrived {
        input,
        cause: ArrivedCause::Row,
    }))
}

/// Puts off the next read of an undecided lease by the paced reads' step, 1 s doubling to 64 s.
fn read_later(tx: &WriteTransaction<'_>, offer: &LeaseOffer, now: i64) -> Result<(), Error> {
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
fn reconcile_claim(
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
    claim.work = DeliveryWork::Reconcile(crate::sessions::arrival::SettleRead {
        turn: None,
        server: None,
        watching: true,
        latest_only: false,
        reply: None,
    });
    Ok(claim)
}

/// Ends the lease `offer` in `state`.
fn close(
    tx: &WriteTransaction<'_>,
    offer: &LeaseOffer,
    state: PollingLeaseState,
) -> Result<(), Error> {
    tx.execute(
        "UPDATE polling_leases SET state=?3 WHERE delivery_id=?1 AND fence=?2",
        params![
            offer.id.as_str(),
            offer.fence.as_sqlite_integer(),
            state.as_str()
        ],
    )?;
    Ok(())
}

fn read(db: &Connection, lead: LeadTarget, offer: &LeaseOffer) -> Result<LeaseSend, Error> {
    allow_target(
        db,
        &Actor::agent_session(lead.binding().identity().clone()),
        &lead,
    )?;
    let anchor = db
        .query_row(
            "SELECT anchor_generation,anchor_offset,anchor_digest FROM polling_leases
         WHERE delivery_id=?1 AND session_key=?2 AND fence=?3 AND generation=?4
           AND state IN ('offered','authorized')",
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

fn authorize(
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
        "UPDATE polling_leases SET
            state='authorized',anchor_generation=?2,anchor_offset=?3,anchor_digest=?4
         WHERE delivery_id=?1 AND fence=?5 AND state='offered'",
        params![
            offer.id.as_str(),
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

fn finish(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    result: LeaseOutcome,
    confirmed: Option<TranscriptAnchor>,
) -> Result<(), Error> {
    let send = read(tx, lead, &offer)?;
    let (observation, finished) = match result {
        LeaseOutcome::Deferred if send.anchor.is_none() => (
            DeliveryObservation::NotSubmitted,
            PollingLeaseState::Deferred,
        ),
        // The plugin's `{ drop }`: the prompt did not enter, and it is sent again.
        LeaseOutcome::Dropped if send.anchor.is_some() => (
            DeliveryObservation::NotSubmitted,
            PollingLeaseState::Dropped,
        ),
        LeaseOutcome::Started(input) if confirmed.is_some() && send.anchor == confirmed => (
            DeliveryObservation::Arrival(Arrival::Arrived {
                input: ArrivedInput {
                    turn_id: input.turn_id,
                    entry_id: Some(input.entry_id),
                },
                cause: ArrivedCause::Row,
            }),
            PollingLeaseState::Started,
        ),
        _ => return Err(Error::Conflict),
    };
    let state: String = tx.query_row(
        "SELECT state FROM messages WHERE message_id=?1",
        [offer.id.as_str()],
        |row| row.get(0),
    )?;
    // A message rejected without proof settles late only under a read of its own.
    if state == "rejected" {
        if finished == PollingLeaseState::Deferred {
            return Err(Error::Conflict);
        }
        let claim = reconcile_claim(tx, &offer, send.claim)?;
        if finished == PollingLeaseState::Dropped {
            delivery::finish_dropped(tx, claim)?;
        } else {
            delivery::finish(tx, claim, observation)?;
        }
    } else {
        delivery::finish(tx, send.claim, observation)?;
    }
    close(tx, &offer, finished)
}

fn replay(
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
        "SELECT c.state,m.agent_turn_id,m.agent_input_id
         FROM polling_leases c JOIN messages m ON m.message_id=c.delivery_id
         WHERE c.delivery_id=?1 AND c.fence=?2 AND c.generation=?3 AND c.session_key=?4 AND m.run_id=?5",
        params![offer.id.as_str(),offer.fence.as_sqlite_integer(),offer.generation,lead.session_key().as_str(),lead.run_id().as_str()],
        |row| Ok((row.get::<_, String>(0)?,row.get::<_, Option<String>>(1)?,row.get::<_, Option<String>>(2)?)),
    ).optional()?;
    let Some((state, turn, input)) = previous else {
        return Ok(false);
    };
    let state: PollingLeaseState = parse(&state)?;
    if PollingLeaseState::OPEN.contains(&state) {
        return Ok(false);
    }
    let same = match outcome {
        LeaseAck::Deferred => state == PollingLeaseState::Deferred,
        LeaseAck::Dropped => state == PollingLeaseState::Dropped,
        LeaseAck::Started(value) => {
            state == PollingLeaseState::Started
                && turn.as_deref() == Some(value.turn_id.as_str())
                && input.as_deref() == Some(value.entry_id.as_str())
        }
    };
    if !same {
        return Err(Error::Conflict);
    }
    Ok(true)
}

/// The polled send of `lead`'s agent.
fn polled_send<'a>(core: &'a Core, lead: &LeadTarget) -> Result<&'a dyn PolledSend, Error> {
    let provider = lead.binding().identity().provider();
    core.providers()?
        .agents()
        .get(provider)?
        .provider
        .polled_send()
        .ok_or(Error::Unavailable)
}
