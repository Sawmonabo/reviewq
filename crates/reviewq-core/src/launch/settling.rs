//! The launches the settling task holds: one handed over at its launcher's cut, one the arrival
//! rule ended without proof while it is watched, and every launch a stop left open. Each is
//! read from the agent's own record until it settles; the settling task is the only writer of
//! a row it holds.

use std::os::unix::ffi::OsStrExt;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::api::launch::LaunchState;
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
                    // A read that panics is one the agent did not answer: the row is read
                    // again at its pace.
                    Ok(agent) => {
                        let check = open.check(self.ask.clone());
                        AssertUnwindSafe(agent.provider.launcher().settle_launch(check))
                            .catch_unwind()
                            .await
                            .unwrap_or(LaunchRead::Unread)
                    }
                    Err(_) => LaunchRead::Unread,
                }
            }
        };
        self.record(core, read).await
    }

    async fn record(mut self: Box<Self>, core: Core, read: LaunchRead) -> Next {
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
                    Ok(Some(receipt)) if receipt.value.state != LaunchState::Pending => {
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        Next::Settled
                    }
                    Ok(Some(_)) | Err(_) => Next::Again(self),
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
                    Ok(receipt) if receipt.value.state != LaunchState::Pending => {
                        read.watching = true;
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        self.keep_read(&core).await;
                        Next::Again(self)
                    }
                    Ok(_) | Err(_) => Next::Again(self),
                };
            }
            LaunchRead::Listed { proof, job } => {
                return match core.confirm_listed(self.id.clone(), *proof, job).await {
                    Ok(receipt) => {
                        self.send(LaunchVerdict::Ended(Box::new(receipt)));
                        Next::Settled
                    }
                    Err(Error::Conflict) => self.finish(&core, LaunchEnd::NeverStarted).await,
                    Err(_) => Next::Again(self),
                };
            }
            LaunchRead::Absent { empty: true } => LaunchEnd::Empty,
            LaunchRead::Absent { empty: false } => LaunchEnd::NeverStarted,
        };
        self.finish(&core, end).await
    }

    /// Records `end`. An attempt the end's guard left pending is read again, so no attempt
    /// leaves the task while it is still open.
    async fn finish(mut self: Box<Self>, core: &Core, end: LaunchEnd) -> Next {
        match core.finish_launch(self.id.clone(), end).await {
            Ok(receipt) if receipt.value.state != LaunchState::Pending => {
                self.send(LaunchVerdict::Ended(Box::new(receipt)));
                Next::Settled
            }
            Ok(_) | Err(_) => Next::Again(self),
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

/// The launches one unlinked session's registration hands over, read together with one read
/// of the agent's list: each one the list shows is confirmed, and any other read leaves it as it
/// is.
struct UnlinkedLaunches(Vec<DeliveryId>);

impl UnlinkedLaunches {
    async fn settle(mut self: Box<Self>, core: Core) -> Next {
        let ids = self.0.clone();
        let found = core
            .store()
            .read(move |db| {
                let mut open = Vec::new();
                for id in ids {
                    if let Some(attempt) = open_attempt(db, &id)? {
                        open.push((id, attempt));
                    }
                }
                Ok::<_, Error>(open)
            })
            .await;
        let Ok(open) = found else {
            return Next::Again(self);
        };
        let Some(provider) = open.first().map(|(_, open)| open.receipt.provider.clone()) else {
            return Next::Settled;
        };
        let Ok(agent) = core
            .providers()
            .and_then(|providers| providers.agents().get(&provider))
        else {
            return Next::Settled;
        };
        let (ids, checks): (Vec<_>, Vec<_>) = open
            .into_iter()
            .map(|(id, open)| (id, open.check(LaunchAsk::Listed)))
            .unzip();
        let Ok(reads) = AssertUnwindSafe(agent.provider.launcher().settle_listed(checks))
            .catch_unwind()
            .await
        else {
            return Next::Again(self);
        };
        let mut again = Vec::new();
        for (id, read) in ids.into_iter().zip(reads) {
            let LaunchRead::Listed { proof, job } = read else {
                continue;
            };
            match core.confirm_listed(id.clone(), *proof, job).await {
                Ok(_) | Err(Error::Conflict) => {}
                Err(_) => again.push(id),
            }
        }
        if again.is_empty() {
            return Next::Settled;
        }
        self.0 = again;
        Next::Again(self)
    }
}

impl OpenRow for UnlinkedLaunches {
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

/// An open attempt as a start finds it, before it is handed to the settling task.
struct StoppedLaunch {
    id: String,
    needs_turn: bool,
    converted: bool,
    server: Option<String>,
    state: String,
    created_at_ms: i64,
    turn: Option<String>,
    next: NextRead,
    /// The agent's record showed the launch's input, as an earlier build recorded it.
    seen: bool,
    /// It holds its run and session.
    registered: bool,
}

impl StoppedLaunch {
    /// The end a launch the upgrade found pending takes from its row alone, with no read of the
    /// agent: one whose input the agent's record showed is confirmed with its run. (One its
    /// first turn confirms that holds no run never reached the agent, and the start's recovery
    /// rejected it already; one that holds a turn but no run was rejected by the upgrade.)
    fn end(&self) -> Option<LaunchEnd> {
        (self.state == "pending" && self.converted && self.seen && self.registered)
            .then_some(LaunchEnd::Confirmed)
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

    /// Hands to the settling task, for one read of the agent's list for all of them, every
    /// launch of the context's agent in the context's checkout and home folder that has no
    /// session yet: pending, or rejected with the locator the agent saved. Called when a session
    /// the store does not link yet registers.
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
        if let Ok(ids) = found
            && !ids.is_empty()
        {
            self.settle_later(Box::new(UnlinkedLaunches(ids)), Instant::now());
        }
    }
}

/// Hands every launch a stop left open to the settling task: each pending attempt, and each
/// rejected one that still holds its conversation while the arrival rule watches it. A launch
/// the upgrade found open is read once, at 60 s old, unless its row already decides it.
pub(crate) async fn load_open(core: &Core) {
    let found = core
        .store()
        .read(|db| {
            let mut query = db.prepare_cached(
                "SELECT id, needs_turn, converted, server_process, state, created_at_ms, turn_id,
                   reply_code, reply_data, agent_turn_id IS NOT NULL,
                   run_id IS NOT NULL AND agent_id IS NOT NULL
                 FROM launch_attempts
                 WHERE state='pending'
                    OR (agent_id IS NOT NULL AND state='rejected' AND needs_turn=1)",
            )?;
            let rows = query
                .query_map([], |row| {
                    Ok(StoppedLaunch {
                        id: row.get(0)?,
                        needs_turn: row.get(1)?,
                        converted: row.get(2)?,
                        server: row.get(3)?,
                        state: row.get(4)?,
                        created_at_ms: row.get(5)?,
                        turn: row.get(6)?,
                        next: kept_next(row)?,
                        seen: row.get(9)?,
                        registered: row.get(10)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, Error>(rows)
        })
        .await;
    let now_ms = unix_millis().unwrap_or_default();
    for stopped in found.unwrap_or_default() {
        let Ok(id) = parse::<DeliveryId>(&stopped.id) else {
            continue;
        };
        let pending = stopped.state == "pending";
        if let Some(end) = stopped.end()
            && core
                .finish_launch(id.clone(), end)
                .await
                .is_ok_and(|receipt| receipt.value.state != LaunchState::Pending)
        {
            continue;
        }
        let (ask, at) = match (stopped.needs_turn, stopped.converted) {
            (false, _) => (LaunchAsk::Listed, Instant::now()),
            (true, true) if pending => {
                let age = u64::try_from(now_ms.saturating_sub(stopped.created_at_ms)).unwrap_or(0);
                let wait = CONVERTED_READ_AFTER_MS.saturating_sub(age);
                (
                    LaunchAsk::Converted,
                    Instant::now() + Duration::from_millis(wait),
                )
            }
            (true, _) => (
                LaunchAsk::Rule(Box::new(SettleRead {
                    turn: stopped.turn.and_then(|turn| turn.parse().ok()),
                    server: stopped.server.as_deref().and_then(ProcessIdentity::parse),
                    watching: !pending,
                    latest_only: false,
                    written_at_ms: None,
                    next: stopped.next,
                })),
                Instant::now(),
            ),
        };
        let row = LaunchRow {
            id,
            ask,
            known: None,
            verdict: None,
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

/// Keeps `read`'s turn and the error reply the reads follow with the open attempt `id`.
async fn keep_read(core: &Core, id: &DeliveryId, read: &SettleRead) -> Result<(), Error> {
    let reply = read.next.reply.as_ref();
    let data = reply
        .and_then(|reply| reply.data.as_ref())
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Internal)?;
    let (id, turn) = (id.clone(), read.turn.as_ref().map(|turn| turn.to_string()));
    let code = reply.map(|reply| reply.code);
    core.store()
        .write(move |tx| {
            tx.execute(
                "UPDATE launch_attempts SET turn_id=?2, reply_code=?3, reply_data=?4
                 WHERE id=?1 AND state IN ('pending','rejected')",
                params![id.as_str(), turn, code, data],
            )?;
            Ok::<_, Error>(())
        })
        .await
}

/// What the reads of an open attempt's first turn kept for the next one, from its row: the
/// error reply they follow.
fn kept_next(row: &rusqlite::Row<'_>) -> rusqlite::Result<NextRead> {
    let data: Option<String> = row.get(8)?;
    Ok(NextRead {
        reply: row.get::<_, Option<i64>>(7)?.map(|code| ErrorReply {
            code,
            data: data.and_then(|data| serde_json::from_str(&data).ok()),
        }),
        ..NextRead::default()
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
