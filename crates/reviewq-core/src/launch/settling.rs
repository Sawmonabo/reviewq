//! The launches the settling task holds: one handed over at its launcher's cut, one the arrival
//! rule ended without proof while it is watched, and every launch a stop left open. Each is
//! read from the agent's own record until it settles; the settling task is the only writer of
//! a row it holds.

use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId};
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};

use super::attempts::{Bound, LaunchLocator, LaunchReceipt, bytes, register_bound, validate_job};
use super::progress::{LaunchEnd, LaunchHandOver, LaunchVerdict};
use super::queue::LaunchStore;
use super::queue::pending::ACTORS;
use super::receipts::receipt_by_id;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::SessionProof;
use crate::rows::parse;
use crate::sessions::linking::lead_terms;
use crate::sessions::{
    AgentReply, Arrival, ArrivedInput, ErrorReply, HookContext, NextRead, NoProofCause, SettleRead,
};
use crate::settling::{Next, OpenRow};
use crate::{Core, Error, settings};

#[cfg(test)]
mod tests;

/// How old a launch the upgrade found open is before its one read: an agent may still start a
/// turn from a connection that closed for up to 30 s.
const CONVERTED_READ_AFTER_MS: u64 = 60_000;

/// What an agent is asked about an attempt it started: the attempt, the lead it registered when
/// it registered one, the locator the agent recorded, the attempt's own columns, which an agent
/// reads when its locator lacks them, and what it is asked.
pub struct LaunchCheck {
    pub delivery: DeliveryId,
    /// When the attempt was admitted, in Unix milliseconds.
    pub created_at_ms: i64,
    /// The run's lead the attempt registered, for a check by the lead's turn.
    pub target: Option<LeadTarget>,
    pub locator: Option<LaunchLocator>,
    /// The attempt's checkout, for a check by job.
    pub checkout: Option<AbsolutePath>,
    pub agent_id: Option<AgentSessionId>,
    /// The job the agent was seen running, or else the job it acknowledged.
    pub agent_job_id: Option<String>,
    /// The home folder the attempt started in: the locator's, else the recorded session's.
    pub agent_home: Option<AbsolutePath>,
    pub ask: LaunchAsk,
}

/// What the agent is asked about a launch.
#[derive(Clone)]
pub enum LaunchAsk {
    /// The arrival rule's read of the first turn, with what it knows of the request.
    Rule(Box<SettleRead>),
    /// Whether the agent's list of sessions shows the launch.
    Listed,
    /// The one read of a launch the upgrade found open, which holds no server identity: the
    /// conversation's first turn, from the agent, or else from its saved file.
    Converted,
}

/// What a read of the agent's record shows of a launch.
pub enum LaunchRead {
    /// The arrival rule's result for the first turn, and what the read hands the next one.
    Arrival(Arrival, Box<NextRead>),
    /// The session the agent's list shows running the launch, and its job.
    Listed {
        proof: Box<SessionProof>,
        job: String,
    },
    /// The conversation's first turn.
    Turn(ArrivedInput),
    /// Nothing shows the launch. `empty` when the read showed the conversation holds no turn at
    /// all, or has no saved file.
    Absent { empty: bool },
    /// The agent could not be read now.
    Unread,
}

/// One launch the settling task holds.
struct LaunchRow {
    id: DeliveryId,
    ask: LaunchAsk,
    /// The result the reply already gave, recorded at the next read without asking again.
    known: Option<Arrival>,
    /// The launch task waiting for the verdict, while it waits.
    verdict: Option<oneshot::Sender<LaunchVerdict>>,
    /// Read once for a session that registered: only a listing confirms it, and anything else
    /// leaves it as it is.
    only_confirms: bool,
}

impl LaunchRow {
    async fn settle(mut self: Box<Self>, core: Core) -> Next {
        let id = self.id.clone();
        let found = core.store().read(move |db| open_attempt(db, &id)).await;
        let open = match found {
            Ok(Some(open)) => open,
            Ok(None) => return self.ended(&core).await,
            Err(_) => return Next::Again(self),
        };
        let read = match self.known.take() {
            Some(known) => {
                let next = match &self.ask {
                    LaunchAsk::Rule(read) => read.next.clone(),
                    _ => NextRead::default(),
                };
                LaunchRead::Arrival(known, Box::new(next))
            }
            None => {
                let agent = core
                    .providers()
                    .and_then(|providers| providers.agents().get(&open.receipt.provider));
                match agent {
                    Ok(agent) => {
                        let check = open.check(self.ask.clone());
                        agent.provider.launcher().settle_launch(check).await
                    }
                    Err(_) => LaunchRead::Unread,
                }
            }
        };
        self.record(core, read).await
    }

    async fn record(mut self: Box<Self>, core: Core, read: LaunchRead) -> Next {
        if self.only_confirms && !matches!(read, LaunchRead::Listed { .. }) {
            return Next::Settled;
        }
        let read = match read {
            LaunchRead::Arrival(arrival, next) => {
                if let LaunchAsk::Rule(read) = &mut self.ask {
                    read.next = *next;
                }
                LaunchRead::Arrival(arrival, Box::default())
            }
            read => read,
        };
        let end = match read {
            LaunchRead::Unread => return Next::Again(self),
            LaunchRead::Arrival(Arrival::Pending { turn }, _) => {
                if let (LaunchAsk::Rule(read), Some(turn)) = (&mut self.ask, turn) {
                    read.turn = Some(turn);
                }
                self.keep_read(&core).await;
                return Next::Again(self);
            }
            LaunchRead::Arrival(Arrival::Arrived { input, .. }, _) | LaunchRead::Turn(input) => {
                LaunchEnd::Arrived(input)
            }
            // A refusal that ran nothing sends a launch whose task waits back to the line.
            LaunchRead::Arrival(Arrival::Retry { .. }, _) if self.verdict.is_some() => {
                return match core.drop_unreached_run(self.id.clone()).await {
                    Ok(None) => {
                        self.send(LaunchVerdict::Retry);
                        Next::Settled
                    }
                    Ok(Some(receipt)) => {
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        Next::Settled
                    }
                    Err(_) => Next::Again(self),
                };
            }
            LaunchRead::Arrival(Arrival::Retry { .. } | Arrival::Refused { .. }, _) => {
                LaunchEnd::NeverStarted
            }
            // The server that held the request is gone, or the conversation is not where the
            // launch was sent, and its record shows nothing: the watch ends, and the attempt lets
            // go of its conversation.
            LaunchRead::Arrival(
                Arrival::NoProof {
                    cause: NoProofCause::ServerGone | NoProofCause::UnknownConversation,
                    ..
                },
                _,
            ) => LaunchEnd::NeverStarted,
            LaunchRead::Arrival(Arrival::NoProof { .. }, _) => {
                let LaunchAsk::Rule(read) = &mut self.ask else {
                    return Next::Again(self);
                };
                if read.watching {
                    self.keep_read(&core).await;
                    return Next::Again(self);
                }
                return match core
                    .finish_launch(self.id.clone(), LaunchEnd::Unproved)
                    .await
                {
                    Ok(receipt) => {
                        read.watching = true;
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        self.keep_read(&core).await;
                        Next::Again(self)
                    }
                    Err(_) => Next::Again(self),
                };
            }
            LaunchRead::Listed { proof, job } => {
                return match core.confirm_listed(self.id.clone(), *proof, job).await {
                    Ok(receipt) => {
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        Next::Settled
                    }
                    Err(Error::Conflict) if self.only_confirms => Next::Settled,
                    Err(Error::Conflict) => self.finish(&core, LaunchEnd::NeverStarted).await,
                    Err(_) => Next::Again(self),
                };
            }
            LaunchRead::Absent { empty: true } => LaunchEnd::Empty,
            LaunchRead::Absent { empty: false } => LaunchEnd::NeverStarted,
        };
        self.finish(&core, end).await
    }

    async fn finish(mut self: Box<Self>, core: &Core, end: LaunchEnd) -> Next {
        match core.finish_launch(self.id.clone(), end).await {
            Ok(receipt) => {
                self.send(LaunchVerdict::Ended(Box::new(receipt)));
                Next::Settled
            }
            Err(_) => Next::Again(self),
        }
    }

    /// Settles a row whose attempt is no longer open: its waiting task reads it as it is.
    async fn ended(mut self: Box<Self>, core: &Core) -> Next {
        if self.verdict.is_some() {
            let id = self.id.clone();
            let receipt = core
                .store()
                .read(move |db| snapshot(db, receipt_by_id(db, &id)?))
                .await;
            match receipt {
                Ok(receipt) => self.send(LaunchVerdict::Ended(Box::new(receipt))),
                // A row gone with its attempt was withdrawn, so the launch tries again.
                Err(Error::NotFound) => self.send(LaunchVerdict::Retry),
                Err(_) => return Next::Again(self),
            }
        }
        Next::Settled
    }

    fn send(&mut self, verdict: LaunchVerdict) {
        if let Some(waiting) = self.verdict.take() {
            let _ = waiting.send(verdict);
        }
    }

    /// Keeps what the arrival rule's reads know of the first turn with the attempt, so a read
    /// after a restart goes on from it. A write that fails loses nothing while the service runs:
    /// the row holds it too.
    async fn keep_read(&self, core: &Core) {
        if let LaunchAsk::Rule(read) = &self.ask {
            let _ = keep_read(core, &self.id, read).await;
        }
    }
}

impl OpenRow for LaunchRow {
    fn read(self: Box<Self>, core: Core) -> BoxFuture<'static, Next> {
        Box::pin(self.settle(core))
    }
}

/// An attempt the settling task may still settle, with what its read needs.
struct OpenAttempt {
    receipt: LaunchReceipt,
    target: Option<LeadTarget>,
}

impl OpenAttempt {
    fn check(self, ask: LaunchAsk) -> LaunchCheck {
        let receipt = self.receipt;
        LaunchCheck {
            delivery: receipt.id,
            created_at_ms: receipt.created_at_ms,
            target: self.target,
            locator: receipt.locator,
            checkout: receipt.checkout,
            agent_id: receipt.agent_session_id,
            agent_job_id: receipt.job,
            agent_home: receipt.agent_home,
            ask,
        }
    }
}

impl Core {
    /// Confirms the attempt `id`, pending or rejected without a session, with the session the
    /// agent's list shows running it: its run is registered and its review pass opened in the
    /// same write.
    async fn confirm_listed(
        &self,
        id: DeliveryId,
        proof: SessionProof,
        job: String,
    ) -> Result<Snapshot<LaunchReceipt>, Error> {
        validate_job(&job)?;
        let terms = lead_terms(self, proof.binding.identity().provider())?;
        self.store()
            .write(move |tx| {
                let value = receipt_by_id(tx, &id)?;
                let identity = proof.binding.identity().clone();
                let (Some(home), Some(checkout)) = (&value.agent_home, &value.checkout) else {
                    return Err(Error::Conflict);
                };
                if identity.provider() != &value.provider
                    || identity.agent_home() != home
                    || proof.binding.cwd() != checkout
                    || value
                        .agent_session_id
                        .as_ref()
                        .is_some_and(|expected| expected != identity.agent_session_id())
                    || value.job.as_ref().is_some_and(|expected| expected != &job)
                {
                    return Err(Error::Conflict);
                }
                let (key, state): (Vec<u8>, String) = tx.query_row(
                    "SELECT actor, state FROM launch_attempts WHERE id=?1",
                    [id.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if state == "confirmed" {
                    return snapshot(tx, value);
                }
                let actor = ACTORS
                    .map(|actor| actor())
                    .into_iter()
                    .find(|actor| actor.key() == key.as_slice())
                    .ok_or(Error::Conflict)?;
                let claimed: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM launch_attempts
                       WHERE id<>?1 AND provider=?4 AND agent_home=?2 AND agent_id=?3)",
                    params![
                        id.as_str(),
                        bytes(identity.agent_home()),
                        identity.agent_session_id().as_str(),
                        identity.provider().as_str()
                    ],
                    |row| row.get(0),
                )?;
                if claimed {
                    return Err(Error::Conflict);
                }
                // The agent already started this session. Its attempt settles even if its
                // MR head or settings changed after the launch.
                let bound = Bound {
                    review: value.review.clone(),
                    settings: settings::revision(tx)?,
                };
                register_bound(tx, actor, &id, bound, proof, terms, None)?;
                let time = unix_millis().ok_or(Error::Internal)?;
                tx.execute(
                    "UPDATE launch_attempts SET state='confirmed',agent_home=?2,agent_id=?3,
                       agent_job_id=?4,updated_at_ms=max(updated_at_ms,?5)
                     WHERE id=?1 AND state IN ('pending','rejected')",
                    params![
                        id.as_str(),
                        bytes(identity.agent_home()),
                        identity.agent_session_id().as_str(),
                        job,
                        time
                    ],
                )?;
                crate::reports::passes::open_for_launch(tx, id.as_str(), time)?;
                crate::events::record(tx, &[ResourceKey::Review(Some(value.review.clone()))])?;
                snapshot(tx, receipt_by_id(tx, &id)?)
            })
            .await
    }

    /// Hands to the settling task, for one read of the agent's list, every launch of the
    /// context's agent in the context's checkout and home folder that has no session yet:
    /// pending, or rejected with the locator the agent saved. Called when a session the store
    /// does not link yet registers.
    pub(crate) async fn settle_unlinked_launches(&self, context: &HookContext) {
        let home = context.agent_home.as_path().as_os_str().as_bytes().to_vec();
        let (checkout, provider) = (
            context.cwd.as_path().as_os_str().as_bytes().to_vec(),
            context.provider.clone(),
        );
        let found = self
            .store()
            .read(move |db| {
                let saved_home = serde_json::to_string(&home).map_err(|_| Error::Internal)?;
                let mut query = db.prepare_cached(
                    "SELECT id FROM launch_attempts
                     WHERE provider=?1 AND checkout=?2 AND needs_turn=0 AND agent_id IS NULL
                       AND state IN ('pending','rejected') AND agent_locator IS NOT NULL
                       AND json_extract(agent_locator,'$.agent_home')=?3",
                )?;
                let ids = query
                    .query_map(params![provider.as_str(), checkout, saved_home], |row| {
                        row.get::<_, String>(0)
                    })?
                    .map(|id| parse(&id?))
                    .collect::<Result<Vec<DeliveryId>, Error>>()?;
                Ok::<_, Error>(ids)
            })
            .await;
        for id in found.unwrap_or_default() {
            self.settle_later(
                Box::new(LaunchRow {
                    id,
                    ask: LaunchAsk::Listed,
                    known: None,
                    verdict: None,
                    only_confirms: true,
                }),
                Instant::now(),
            );
        }
    }
}

/// Hands every launch a stop left open to the settling task: each pending attempt, and each
/// rejected one that still holds its conversation while the arrival rule watches it. A launch
/// the upgrade found open is read once, at 60 s old.
pub(crate) async fn load_open(core: &Core) {
    let found = core
        .store()
        .read(|db| {
            let mut query = db.prepare_cached(
                "SELECT id, needs_turn, converted, server_process, state, created_at_ms, turn_id,
                   reply_code, reply_data, read_head, read_cursor, read_complete, read_part,
                   read_items, read_page, sent_at_ms
                 FROM launch_attempts
                 WHERE state='pending'
                    OR (agent_id IS NOT NULL AND state='rejected' AND needs_turn=1)",
            )?;
            let rows = query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        kept_next(row)?,
                        row.get::<_, Option<i64>>(15)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, Error>(rows)
        })
        .await;
    let now_ms = unix_millis().unwrap_or_default();
    for (id, needs_turn, converted, server, state, created_at_ms, turn, next, written_at_ms) in
        found.unwrap_or_default()
    {
        let Ok(id) = parse::<DeliveryId>(&id) else {
            continue;
        };
        let (ask, at) = match (needs_turn, converted) {
            (false, _) => (LaunchAsk::Listed, Instant::now()),
            (true, true) if state == "pending" => {
                let age = u64::try_from(now_ms.saturating_sub(created_at_ms)).unwrap_or(0);
                let wait = CONVERTED_READ_AFTER_MS.saturating_sub(age);
                (
                    LaunchAsk::Converted,
                    Instant::now() + Duration::from_millis(wait),
                )
            }
            (true, _) => (
                LaunchAsk::Rule(Box::new(SettleRead {
                    turn: turn.and_then(|turn| turn.parse().ok()),
                    server: server.as_deref().and_then(ProcessIdentity::parse),
                    watching: state == "rejected",
                    latest_only: false,
                    // A launch whose read was not kept, or one an earlier build started, has
                    // no write time; it was written after it was created.
                    written_at_ms: written_at_ms.or(Some(created_at_ms)),
                    next,
                })),
                Instant::now(),
            ),
        };
        let row = LaunchRow {
            id,
            ask,
            known: None,
            verdict: None,
            only_confirms: false,
        };
        core.settle_later(Box::new(row), at);
    }
}

/// Hands the attempt `id` to the settling task: at once, or once its reply came.
pub(super) fn hand_over(
    core: &Core,
    id: DeliveryId,
    over: LaunchHandOver,
    verdict: Option<oneshot::Sender<LaunchVerdict>>,
) {
    let (ask, reply) = match over {
        LaunchHandOver::Written { reply, read } => (LaunchAsk::Rule(read), reply),
        LaunchHandOver::Ended => (LaunchAsk::Listed, None),
    };
    let mut row = Box::new(LaunchRow {
        id,
        ask,
        known: None,
        verdict,
        only_confirms: false,
    });
    let core = core.clone();
    tokio::spawn(async move {
        if let Some(reply) = reply {
            let reply = reply.await;
            if let LaunchAsk::Rule(read) = &mut row.ask {
                match crate::sessions::arrival::from_reply(read.turn.as_ref(), &reply) {
                    Some(Arrival::Pending { turn }) => read.turn = turn,
                    Some(arrival) => row.known = Some(arrival),
                    None => {
                        if let AgentReply::Error(error) = reply {
                            read.next.reply = Some(error);
                        }
                    }
                }
            }
        }
        // Kept before the read, so a read after a restart still follows it.
        row.keep_read(&core).await;
        core.settle_later(row, Instant::now());
    });
}

/// Keeps `read`'s turn and what it hands the next read with the open attempt `id`.
async fn keep_read(core: &Core, id: &DeliveryId, read: &SettleRead) -> Result<(), Error> {
    let next = &read.next;
    let reply = next.reply.as_ref();
    let data = reply
        .and_then(|reply| reply.data.as_ref())
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Internal)?;
    let (id, turn) = (id.clone(), read.turn.as_ref().map(|turn| turn.to_string()));
    let (code, head, cursor) = (
        reply.map(|reply| reply.code),
        next.head.clone(),
        next.cursor.clone(),
    );
    let (part, items, page) = (next.part.clone(), next.items.clone(), next.page);
    let (complete, written_at_ms) = (next.complete, read.written_at_ms);
    core.store()
        .write(move |tx| {
            tx.execute(
                "UPDATE launch_attempts SET turn_id=?2, reply_code=?3, reply_data=?4,
                   read_head=?5, read_cursor=?6, read_complete=?7, read_part=?8, read_items=?9,
                   read_page=?10, sent_at_ms=?11
                 WHERE id=?1 AND state IN ('pending','rejected')",
                params![
                    id.as_str(),
                    turn,
                    code,
                    data,
                    head,
                    cursor,
                    complete,
                    part,
                    items,
                    page,
                    written_at_ms
                ],
            )?;
            Ok::<_, Error>(())
        })
        .await
}

/// What the reads of an open attempt's first turn kept for the next one, from its row.
fn kept_next(row: &rusqlite::Row<'_>) -> rusqlite::Result<NextRead> {
    let data: Option<String> = row.get(8)?;
    Ok(NextRead {
        reply: row.get::<_, Option<i64>>(7)?.map(|code| ErrorReply {
            code,
            data: data.and_then(|data| serde_json::from_str(&data).ok()),
        }),
        head: row.get(9)?,
        cursor: row.get(10)?,
        part: row.get(12)?,
        items: row.get(13)?,
        page: row.get(14)?,
        complete: row.get(11)?,
    })
}

/// The attempt `id` while it is open: pending, or rejected holding its conversation or with
/// the locator the agent saved.
fn open_attempt(db: &Connection, id: &DeliveryId) -> Result<Option<OpenAttempt>, Error> {
    let open: Option<Option<String>> = db
        .query_row(
            "SELECT run_id FROM launch_attempts WHERE id=?1 AND (state='pending'
               OR (state='rejected' AND (agent_id IS NOT NULL OR agent_locator IS NOT NULL)))",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(run) = open else {
        return Ok(None);
    };
    let target = match run {
        Some(run) => crate::sessions::lead_for_run(db, &parse(&run)?)?,
        None => None,
    };
    Ok(Some(OpenAttempt {
        receipt: receipt_by_id(db, id)?,
        target,
    }))
}
