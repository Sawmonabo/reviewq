//! Part 4 of the arrival rule: a pass over the hand-overs whose plugin is gone, which no
//! offer settles, paced like the reads that settle a sent message.

use reviewq_protocol::ids::ProviderId;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::{LeaseOffer, PollingLeaseState, close, read, read_later, row_arrival};
use crate::actor::Actor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{HostProof, PromptRecord, TranscriptAnchor};
use crate::providers::agents::services::AgentStore;
use crate::rows::parse;
use crate::sessions::arrival::{Arrival, ArrivedCause, NoProofCause};
use crate::sessions::delivery;
use crate::sessions::presence::process_proved_gone;
use crate::sessions::{DeliveryObservation, DeliveryWork, MessageBody};
use crate::transcripts::TranscriptSession;
use crate::{Core, Error};

/// How many leases whose plugin is gone one pass visits.
const UNATTENDED_LIMIT: u32 = 16;

/// The SQL after `SELECT` of the authorized leases of agent `?1` whose message is still being
/// delivered and whose plugin shows no live presence.
const UNATTENDED_FROM: &str = "FROM polling_leases c JOIN outbox o USING(delivery_id)
     JOIN messages m ON m.message_id=c.delivery_id
     JOIN sessions s ON s.run_id=m.run_id AND s.session_key=m.session_key
     WHERE s.provider=?1 AND c.state='authorized' AND m.state='dispatching'
       AND NOT EXISTS (SELECT 1 FROM session_presence p
                       WHERE p.session_key=c.session_key AND reviewq_presence_live(p.seen_at_ms))";

/// A hand-over whose plugin is gone: its lease, the lead, the transcript and what to find.
struct Unattended {
    offer: LeaseOffer,
    lead: LeadTarget,
    session: TranscriptSession,
    anchor: TranscriptAnchor,
    body: MessageBody,
}

/// Part 4 of the arrival rule: settles the hand-overs of `agent` whose plugin is gone and whose
/// claim time passed, at the paced reads' pace. A process proven gone is read once from the
/// transcript, and a transcript that cannot be read then shows nothing; one nothing can judge,
/// as in another pid namespace, ends without proof; one still running waits. What fails for
/// one lease puts off that lease alone. Answers when the next such lease is due.
pub async fn settle_unattended(core: &Core, agent: &ProviderId) -> Result<Option<i64>, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    let provider = agent.clone();
    let (leases, mut later) = core
        .store()
        .read(move |db| unattended(db, &provider, now))
        .await?;
    if !leases.is_empty() {
        let registered = core.providers()?.agents().get(agent)?;
        let expiry = registered
            .provider
            .sessions()
            .host_expiry()
            .ok_or(Error::Unavailable)?;
        let sends = registered
            .provider
            .polled_send()
            .ok_or(Error::Unavailable)?;
        let keys = leases
            .iter()
            .map(|lease| lease.lead.session_key().clone())
            .collect();
        // A failed read of the agent's rows proves no process gone yet.
        let hosts = match expiry.hosts(keys, &AgentStore::new(core)).await {
            Ok(hosts) if hosts.len() == leases.len() => hosts,
            _ => vec![HostProof::Running; leases.len()],
        };
        for (lease, host) in leases.into_iter().zip(hosts) {
            let gone = matches!(host, HostProof::Gone);
            let arrival = match host {
                HostProof::Running => None,
                HostProof::Unknown => Some(no_proof(NoProofCause::ProcessUnprovable)),
                HostProof::Gone => Some(
                    match sends
                        .find_prompt(lease.session, lease.anchor, lease.body)
                        .await
                    {
                        Ok(PromptRecord::Row(input)) => Arrival::Arrived {
                            input,
                            cause: ArrivedCause::Row,
                        },
                        Ok(PromptRecord::Queued) => no_proof(NoProofCause::ExitQueued),
                        Ok(PromptRecord::Removed) => no_proof(NoProofCause::Removed),
                        Ok(PromptRecord::Absent) | Err(_) => no_proof(NoProofCause::ProcessGone),
                    },
                ),
            };
            let (lead, offer) = (lease.lead, lease.offer.clone());
            let settled = core
                .store()
                .write(move |tx| {
                    // The process is proved gone, which ends its presence and its stops in
                    // the same write.
                    // The host read is the one stored with the session's presence, so only that
                    // presence, while it is still the lease's generation, is proved gone.
                    let stored: Option<String> = if gone {
                        tx.query_row(
                            "SELECT generation FROM session_presence WHERE session_key=?1",
                            [lead.session_key().as_str()],
                            |row| row.get(0),
                        )
                        .optional()?
                    } else {
                        None
                    };
                    let marked = match stored {
                        Some(generation) if generation == offer.generation => {
                            process_proved_gone(tx, lead.run_id(), lead.session_key(), &generation)?
                        }
                        _ => Vec::new(),
                    };
                    settle_lease(tx, lead, offer, arrival, now)?;
                    Ok::<_, Error>(marked)
                })
                .await;
            match settled {
                Ok(marked) => core.settle_marked_stops(marked),
                Err(_) => later.push(lease.offer),
            }
        }
    }
    if !later.is_empty() {
        core.store()
            .write(move |tx| {
                for offer in &later {
                    read_later(tx, offer, now)?;
                }
                Ok::<_, Error>(())
            })
            .await?;
    }
    let provider = agent.clone();
    core.store()
        .read(move |db| next_unattended(db, &provider))
        .await
}

/// The due leases of `agent` whose plugin is gone, at most `UNATTENDED_LIMIT`, and the offers
/// among them the pass cannot read, no longer of the run's lead, with nothing handed over or
/// failing to read, which wait for a later pass.
fn unattended(
    db: &Connection,
    agent: &ProviderId,
    now: i64,
) -> Result<(Vec<Unattended>, Vec<LeaseOffer>), Error> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT c.delivery_id,c.fence,c.generation,m.run_id,m.session_key {UNATTENDED_FROM}
           AND o.due_at_ms<=?2 ORDER BY o.due_at_ms,c.delivery_id LIMIT ?3"
    ))?;
    let rows = statement
        .query_map(params![agent.as_str(), now, UNATTENDED_LIMIT], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut leases, mut unreadable) = (Vec::new(), Vec::new());
    for (id, fence, generation, run, session) in rows {
        let offer = LeaseOffer {
            id: parse(&id)?,
            fence: fence.try_into().map_err(|_| Error::Internal)?,
            generation,
        };
        match lease(db, &offer, &run, &session) {
            Ok(Some((lead, session, anchor, body))) => leases.push(Unattended {
                offer,
                lead,
                session,
                anchor,
                body,
            }),
            Ok(None) | Err(_) => unreadable.push(offer),
        }
    }
    Ok((leases, unreadable))
}

/// What the pass reads to settle the lease `offer` of `session` in `run`: the lead, the
/// transcript, the anchor and the message; `None` when the lease is no longer of the run's lead
/// or handed nothing over.
fn lease(
    db: &Connection,
    offer: &LeaseOffer,
    run: &str,
    session: &str,
) -> Result<Option<(LeadTarget, TranscriptSession, TranscriptAnchor, MessageBody)>, Error> {
    let run = parse(run)?;
    let Some(lead) = crate::sessions::lead_for_run(db, &run)?
        .filter(|lead| lead.session_key().as_str() == session)
    else {
        return Ok(None);
    };
    let transcript =
        crate::transcripts::session::load(db, &Actor::local_operator(), run, parse(session)?)?;
    let send = read(db, lead.clone(), offer)?;
    let (Some(anchor), DeliveryWork::Dispatch { text, .. }) = (send.anchor, send.claim.work) else {
        return Ok(None);
    };
    Ok(Some((lead, transcript, anchor, text)))
}

/// When the next lease of `agent` whose plugin is gone is due.
fn next_unattended(db: &Connection, agent: &ProviderId) -> Result<Option<i64>, Error> {
    Ok(db
        .prepare_cached(&format!("SELECT min(o.due_at_ms) {UNATTENDED_FROM}"))?
        .query_row([agent.as_str()], |row| row.get(0))?)
}

/// Records what the pass found of the lease `offer`, while it is still open and its message
/// still being delivered: `None` reads it again later.
fn settle_lease(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    offer: LeaseOffer,
    arrival: Option<Arrival>,
    now: i64,
) -> Result<(), Error> {
    let state: String = tx.query_row(
        "SELECT state FROM messages WHERE message_id=?1",
        [offer.id.as_str()],
        |row| row.get(0),
    )?;
    if state != "dispatching" {
        return Ok(());
    }
    let arrival = match arrival {
        None => return read_later(tx, &offer, now),
        Some(Arrival::Arrived { input, .. }) => {
            match row_arrival(tx, &lead, &offer, input, true)? {
                Some(arrival) => arrival,
                None => return read_later(tx, &offer, now),
            }
        }
        Some(arrival) => arrival,
    };
    let send = read(tx, lead, &offer)?;
    let started = matches!(arrival, Arrival::Arrived { .. });
    delivery::finish(tx, send.claim, DeliveryObservation::Arrival(arrival))?;
    if started {
        close(tx, &offer, PollingLeaseState::Started)?;
    }
    Ok(())
}

fn no_proof(cause: NoProofCause) -> Arrival {
    Arrival::NoProof { cause, reply: None }
}
