use std::time::Duration;

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, GitSha, RunId, SessionKey, SubmissionId};
use reviewq_utils::clock::unix_millis;
use tokio::time::Instant;

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::SessionTarget;
use crate::retry::until_recorded;
use crate::sessions::arrival::{self, Dispatched, ErrorReply, NextRead, SettleRead, Written};
use crate::sessions::linking::allow_target;
use crate::sessions::readiness::{self, ReadinessBinding, ReadinessRequirements};
use crate::sessions::{
    DeliveryClaim, DeliveryObservation, DeliveryReceipt, DeliveryRecoveryCursor, DeliveryState,
    DeliveryWork, MAX_RECOVERY_LIMIT, MessageBody, MessageReplay, RecoverableDelivery, ReportRef,
    Sessions, SubmitMessage, WrittenTo, lead_for_run,
};
use crate::{Core, Error};

/// How long one delivery attempt's work before its write may take, from its claim to its
/// write or its recorded outcome. The service cuts `deliver_one` at this time. Within it the
/// host must have written its request, or returned its observation, by
/// `DispatchGuard::deadline`, which leaves `FINISH_RESERVE` for recording it. A written
/// request's reply has no time limit: the dispatch loop's reply set holds it, and a claim that
/// outlives `CLAIM_MS` in the store is read again, where the late reply's record fails its
/// fence. The record itself is made by `until_recorded`, which the cut does not stop, so the
/// claim's lease must outlast this limit and the store's own wait for room, `LONG`.
pub const DELIVERY_LIMIT: Duration = Duration::from_secs(60);
/// The part of `DELIVERY_LIMIT` kept for recording the outcome after the host returns.
const FINISH_RESERVE: Duration = Duration::from_secs(10);

/// The dispatch adapter must call this after preparing the exact request to the agent.
pub struct DispatchGuard {
    core: Core,
    claim: DeliveryClaim,
    workflow_confirmed: bool,
    deadline: Instant,
}

impl DispatchGuard {
    /// When the host must have returned its observation of this delivery attempt.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn async_question(&self) -> Option<&crate::sessions::AsyncQuestionDispatch> {
        match &self.claim.work {
            DeliveryWork::Dispatch { async_question, .. } => async_question.as_deref(),
            DeliveryWork::Reconcile { .. } => None,
        }
    }

    pub fn workflow(&self) -> Option<&crate::sessions::readiness::MessageReadiness> {
        match &self.claim.work {
            DeliveryWork::Dispatch { workflow, .. } => workflow.as_deref(),
            DeliveryWork::Reconcile { .. } => None,
        }
    }

    pub fn is_followup(&self) -> bool {
        self.workflow()
            .is_some_and(|workflow| matches!(workflow.binding, ReadinessBinding::Followup(_)))
    }

    pub fn followup_resume(&self) -> Result<FollowupResume, Error> {
        if !self.is_followup() {
            return Err(Error::Forbidden);
        }
        Ok(FollowupResume {
            core: self.core.clone(),
            claim: self.claim.clone(),
        })
    }

    pub async fn workflow_requirements(
        &self,
    ) -> Result<crate::sessions::readiness::ReadinessRequirements, Error> {
        self.core
            .sessions()
            .workflow_requirements(&self.claim)
            .await
    }

    /// Checks the workflow's review at the Git host under the current settings, and answers the
    /// head it read.
    pub async fn verify_source(&self) -> Result<GitSha, Error> {
        let guard = self.workflow().ok_or(Error::InvalidRequest)?;
        self.core
            .sessions()
            .verify_source(&self.claim, guard, true)
            .await
    }

    /// Records successful revalidation by the adapter immediately before automatic delivery.
    pub fn confirm_workflow(
        mut self,
        settings: &crate::sessions::readiness::ReadyWorkflow,
        head: &reviewq_protocol::ids::GitSha,
    ) -> Result<Self, Error> {
        let guard = self.workflow().ok_or(Error::InvalidRequest)?;
        if &guard.ready != settings || &guard.head != head {
            return Err(Error::StaleRevision);
        }
        self.workflow_confirmed = true;
        Ok(self)
    }

    /// The last check before the request is written, which notes its send with `written`: the
    /// running turn a steer goes into and the agent's server process that takes it.
    pub async fn check(
        self,
        pending_threads: Vec<AgentSessionId>,
        written: WrittenTo,
    ) -> Result<(), Error> {
        if self.workflow().is_some() && !self.workflow_confirmed {
            return Err(Error::Forbidden);
        }
        let sessions = self.core.sessions();
        if self.is_followup() {
            sessions
                .authorize_followup_dispatch(self.claim, pending_threads, written)
                .await
        } else {
            sessions.authorize_dispatch(self.claim, written).await
        }
    }
}

/// Checks a saved lead's existing follow-up claim before loading it.
pub struct FollowupResume {
    core: Core,
    claim: DeliveryClaim,
}

impl FollowupResume {
    pub fn thread(&self) -> &AgentSessionId {
        self.claim.target.binding().identity().agent_session_id()
    }

    pub async fn check(self, pending_threads: Vec<AgentSessionId>) -> Result<(), Error> {
        self.core
            .sessions()
            .authorize_followup_dispatch(self.claim, pending_threads, WrittenTo::default())
            .await
    }
}

/// A request written to an agent, waiting for its reply outside the dispatch loop's slots.
pub struct ReplyWait {
    core: Core,
    agent: ProviderId,
    claim: DeliveryClaim,
    written: Written,
    /// A time before the send was authorized: nothing the agent finished before it holds the
    /// message.
    written_at_ms: Option<i64>,
}

impl ReplyWait {
    /// Waits for the reply, or the connection's end, and records what it gives by the arrival
    /// rule. An error reply is read at once against the agent's record, and kept for every
    /// later read of the message.
    pub async fn settle(self) -> Result<(), Error> {
        let Self {
            core,
            agent,
            claim,
            written,
            written_at_ms,
        } = self;
        let reply = written.reply.await;
        let observation = match arrival::from_reply(written.turn.as_ref(), &reply) {
            Some(arrival) => DeliveryObservation::Arrival(arrival),
            None => {
                let registered = core.providers()?.agents().get(&agent)?;
                let host = registered.provider.direct_send().ok_or(Error::Internal)?;
                let error = match reply {
                    arrival::AgentReply::Error(error) => Some(error),
                    _ => None,
                };
                // Kept before the read, so a read after a restart still follows it. The read
                // carries it too, and its record keeps it, so a failed write here loses nothing
                // while the service runs.
                if let Some(error) = &error {
                    let _ = keep_reply(&core, &claim, error).await;
                }
                host.observe(
                    claim.target.clone(),
                    claim.delivery_id.clone(),
                    SettleRead {
                        turn: written.turn,
                        server: written.server,
                        watching: false,
                        latest_only: false,
                        written_at_ms,
                        next: NextRead {
                            reply: error,
                            ..NextRead::default()
                        },
                    },
                )
                .await
            }
        };
        record(core, claim, observation).await.map(|_| ())
    }
}

impl Sessions<'_> {
    /// Sends a person's message to a lead: `session` of `run`, or the run's lead when none is
    /// named. Each entry checks that sends are allowed before it calls this.
    pub async fn send_to_lead(
        &self,
        actor: Actor,
        run: RunId,
        session: Option<SessionKey>,
        submission: SubmissionId,
        text: MessageBody,
        report: Option<ReportRef>,
    ) -> Result<Snapshot<DeliveryReceipt>, Error> {
        let target = match session {
            Some(session) => self.lookup_lead(actor.clone(), run, session).await?.value,
            None => {
                let caller = actor.clone();
                self.core
                    .store()
                    .read(move |db| {
                        let lead = lead_for_run(db, &run)?.ok_or(Error::NotFound)?;
                        allow_target(db, &caller, &lead)?;
                        Ok::<_, Error>(lead)
                    })
                    .await?
            }
        };
        self.admit_message(
            actor,
            SubmitMessage::user_input(target, submission, text, report),
        )
        .await
    }

    /// The receipt of the message `submission` the actor sent to the lead `session` of `run`.
    pub async fn receipt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        submission: SubmissionId,
    ) -> Result<Snapshot<DeliveryReceipt>, Error> {
        let lead = self.lookup_lead(actor.clone(), run, session).await?.value;
        self.read_receipt(actor, lead.target().clone(), submission)
            .await
    }

    /// Reads a prior submission before resolving a new recipient among current leads.
    pub async fn replay_message(
        &self,
        actor: Actor,
        input: MessageReplay,
    ) -> Result<Option<Snapshot<DeliveryReceipt>>, Error> {
        self.core
            .store()
            .read(move |db| super::replay(db, actor, input))
            .await
    }

    /// Scans due dispatch and reconciliation rows in ascending due time and ID order.
    ///
    /// Accepts 1 through `MAX_RECOVERY_LIMIT`. Start at None on startup or a new
    /// reconciliation pass. The last row's cursor continues the current pass.
    /// State is a hint; dispatch must first confirm queued state and acquire a fence.
    pub async fn recoverable_deliveries(
        &self,
        provider: &ProviderId,
        after: Option<DeliveryRecoveryCursor>,
        limit: u16,
    ) -> Result<Vec<RecoverableDelivery>, Error> {
        if !(1..=MAX_RECOVERY_LIMIT).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let provider = provider.clone();
        self.core
            .store()
            .read(move |tx| super::recoverable(tx, &provider, after, limit))
            .await
    }

    /// Earliest durable due time, including work whose backoff has not elapsed.
    pub async fn next_delivery_due(&self, provider: &ProviderId) -> Result<Option<i64>, Error> {
        let provider = provider.clone();
        self.core
            .store()
            .read(move |tx| super::next_due(tx, &provider))
            .await
    }

    /// Fresh-source proof requirements for exactly one current automatic claim.
    pub(crate) async fn workflow_requirements(
        &self,
        claim: &DeliveryClaim,
    ) -> Result<ReadinessRequirements, Error> {
        let claim = claim.clone();
        self.core
            .store()
            .read(move |db| readiness::workflow_requirements(db, claim))
            .await
    }

    /// Atomically stores the intent, scoped retry receipt and invalidation.
    pub(crate) async fn admit_message(
        &self,
        actor: Actor,
        input: SubmitMessage,
    ) -> Result<Snapshot<DeliveryReceipt>, Error> {
        self.core
            .store()
            .write(move |tx| super::admit(tx, actor, input))
            .await
    }

    /// Reads only the initiating actor's receipt at the original address.
    async fn read_receipt(
        &self,
        actor: Actor,
        target: SessionTarget,
        submission_id: SubmissionId,
    ) -> Result<Snapshot<DeliveryReceipt>, Error> {
        self.core
            .store()
            .read(move |tx| super::read_receipt(tx, actor, target, submission_id))
            .await
    }

    /// Claims the service delivery ID in the exact expected recoverable state.
    async fn claim_delivery(
        &self,
        delivery_id: DeliveryId,
        expected_state: DeliveryState,
    ) -> Result<Option<DeliveryClaim>, Error> {
        self.core
            .store()
            .write(move |tx| super::claim(tx, delivery_id, expected_state))
            .await
    }

    /// Rechecks the current dispatch fence and authority immediately before agent I/O.
    async fn authorize_dispatch(
        &self,
        claim: DeliveryClaim,
        written: WrittenTo,
    ) -> Result<(), Error> {
        self.core
            .store()
            .write(move |tx| {
                super::authorize_dispatch(tx, claim.clone())?;
                super::mark_sent(tx, &claim, &written)
            })
            .await
    }

    /// Also checks an agent's live input requests against the registered follow-up family.
    async fn authorize_followup_dispatch(
        &self,
        claim: DeliveryClaim,
        pending_threads: Vec<AgentSessionId>,
        written: WrittenTo,
    ) -> Result<(), Error> {
        let followups = self
            .core
            .providers()?
            .agents()
            .get(claim.target.binding().identity().provider())?
            .descriptor()
            .capabilities
            .followups;
        self.core
            .store()
            .write(move |tx| {
                readiness::authorize_followup_dispatch(
                    tx,
                    claim.clone(),
                    pending_threads,
                    followups,
                )?;
                super::mark_sent(tx, &claim, &written)
            })
            .await
    }

    /// Commits a matching claim and fence. Started also requires its observed delivery ID to
    /// match the claim. A stale observation returns conflict.
    async fn finish_delivery(
        &self,
        claim: DeliveryClaim,
        observation: DeliveryObservation,
    ) -> Result<DeliveryReceipt, Error> {
        self.core
            .store()
            .write(move |tx| super::finish(tx, claim, observation))
            .await
    }
}

/// Claims `candidate`, a delivery to a session of `agent`, and sends it through the agent's
/// `direct_send` part or reads whether it arrived, and records the outcome. A request written to
/// the agent comes back as the `ReplyWait` the caller holds outside its slot until the reply.
pub async fn deliver_one(
    core: Core,
    agent: ProviderId,
    candidate: RecoverableDelivery,
) -> Result<Option<ReplyWait>, Error> {
    let deadline = Instant::now() + DELIVERY_LIMIT - FINISH_RESERVE;
    let registered = core.providers()?.agents().get(&agent)?;
    let host = registered.provider.direct_send().ok_or(Error::Internal)?;
    let Some(claim) = core
        .sessions()
        .claim_delivery(candidate.cursor.delivery_id, candidate.state)
        .await?
    else {
        return Ok(None);
    };
    let result = match &claim.work {
        DeliveryWork::Dispatch {
            text, report_ref, ..
        } => {
            let written_at_ms = unix_millis();
            let dispatched = host
                .dispatch(
                    claim.target.clone(),
                    claim.delivery_id.clone(),
                    text.clone(),
                    report_ref.clone(),
                    DispatchGuard {
                        core: core.clone(),
                        claim: claim.clone(),
                        workflow_confirmed: false,
                        deadline,
                    },
                )
                .await;
            match dispatched {
                Dispatched::Ended(observation) => observation,
                Dispatched::Written(written) => {
                    return Ok(Some(ReplyWait {
                        core,
                        agent,
                        claim,
                        written,
                        written_at_ms,
                    }));
                }
            }
        }
        DeliveryWork::Reconcile(read) => {
            host.observe(
                claim.target.clone(),
                claim.delivery_id.clone(),
                read.clone(),
            )
            .await
        }
    };
    record(core, claim, result).await
}

/// Keeps the error reply `reply` with `claim`'s message while the claim holds it.
async fn keep_reply(core: &Core, claim: &DeliveryClaim, reply: &ErrorReply) -> Result<(), Error> {
    let data = reply
        .data
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Internal)?;
    let (id, fence, code) = (claim.delivery_id.clone(), claim.fence, reply.code);
    core.store()
        .write(move |tx| {
            tx.execute(
                "UPDATE outbox SET reply_code=?3, reply_data=?4 WHERE delivery_id=?1 AND fence=?2",
                rusqlite::params![id.as_str(), fence.as_sqlite_integer(), code, data],
            )?;
            Ok::<_, Error>(())
        })
        .await
}

/// Records `observation` for `claim` beside the service's cut of the attempt, so a
/// `NotSubmitted` that waits for the store still returns the delivery to the queue.
async fn record(
    core: Core,
    claim: DeliveryClaim,
    observation: DeliveryObservation,
) -> Result<Option<ReplyWait>, Error> {
    until_recorded(move || {
        let core = core.clone();
        let (claim, observation) = (claim.clone(), observation.clone());
        async move { core.sessions().finish_delivery(claim, observation).await }
    })
    .await?;
    Ok(None)
}
