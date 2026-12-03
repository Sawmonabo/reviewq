//! Agent sessions: linking a lead, its presence, delivery of messages to it, its questions,
//! recovery and interrupts, and the ports each agent provides for them.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::sessions::TerminalHandoff;
use reviewq_protocol::ids::{
    AgentSessionId, DeliveryId, ReportHash, RunId, SessionKey, SubmissionId, TurnId,
};
use reviewq_store::events::Topic;
use reviewq_store::{Schema, SqlFunctions};
use reviewq_utils::fs::AbsolutePath;

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::{AgentBinding, SessionTarget};
use crate::providers::agents::provider::{
    AgentInterrupts, AgentQuestions, DirectSend, HookTrust, PolledSend, SessionProof,
};
use crate::providers::agents::transcript::LiveTranscript;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::queue;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::presence::PresenceWatch;
use crate::transcripts::TranscriptSession;
use crate::{Core, Error};

pub use claude::{
    ClaudeHost, ClaudeQuestionAnswers, ClaudeWorkflowContext, PresenceReply, PresenceReport,
    claude_answer_digest,
};
pub use delivery::{
    DELIVERY_LIMIT, DeliveryClaim, DeliveryObservation, DeliveryOutcome, DeliveryReceipt,
    DeliveryRecoveryCursor, DeliveryReport, DeliveryState, DeliveryWork, DispatchGuard,
    FollowupResume, ObservedInput, RecoverableDelivery, RecoverableDeliveryState, deliver_one,
    receipt, send_message,
};
pub use linking::{RegisterLead, authorize_registration, link_proven, register_proven};
pub use messages::{
    MAX_MESSAGE_HISTORY_PAGE, MessageAttachment, MessageBody, MessageHistory, MessageHistoryStore,
    MessagePosition, MessagePurpose, MessageReplay, RecordedMessage, RecordedPurpose, ReportQuote,
    ReportRef, SubmitMessage, display_message_id,
};
pub use polling::{LeaseAck, LeaseOffer, LeaseOutcome, LeaseSend, PollingLeaseState};
pub use presence::{PresenceEvent, WATCH_TICK};
pub use questions::{
    AsyncQuestionDispatch, ObservedAsyncQuestion, Question, QuestionAccess, QuestionAdmission,
    QuestionAnchor, QuestionAnswer, QuestionForm, QuestionKey, QuestionMode, QuestionOption,
    QuestionReceipt, QuestionStatus, QuestionStore, answer_digest, request_id, visible,
};
pub use session_state::{HostActivity, SessionMetadata, SessionState};
pub use subagents::{ClaudeChild, ProvenSubagent};
pub use turns::{HeldQuestion, TurnResult};

pub use crate::sqlite::report_drafts::caller::{
    lead_of_registered_session, run_lead, runs_with_subagent, subagent_recordings,
};

mod callbacks;
mod claude;
mod delivery;
pub mod identity;
pub mod interrupt;
pub(crate) mod linking;
mod messages;
pub(crate) mod polling;
pub(crate) mod presence;
pub(crate) mod questions;
pub mod readiness;
pub mod recovery;
pub(crate) mod session_state;
pub(crate) mod subagents;
mod turns;

/// Maximum size of a startup delivery scan page.
pub const MAX_RECOVERY_LIMIT: u16 = 128;
/// A committed change to the delivery outbox, which wakes the delivery dispatcher.
pub const DELIVERY: Topic = Topic::new("hosts.delivery");
/// The sessions feature's tables, view and indexes.
pub(crate) const SCHEMA: Schema = Schema::new("sessions", &[include_str!("sessions/tables.sql")]);

/// The sessions feature's memory: the presence watch, made before the store opens its
/// connections, behind the SQL functions every connection registers.
pub(crate) struct State {
    pub(crate) presence: Arc<PresenceWatch>,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            presence: Arc::new(PresenceWatch::start()),
        }
    }

    /// Registers `reviewq_presence_live` and `reviewq_presence_gone` over this watch.
    pub(crate) fn sql_functions(&self) -> SqlFunctions {
        let watch = Arc::clone(&self.presence);
        Arc::new(move |connection| presence::register(connection, &watch))
    }
}

pub trait NativeHost:
    AgentQuestions + LiveTranscript + DirectSend + HookTrust + AgentInterrupts + Send + Sync
{
    fn prove(&self, native_id: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>>;
    fn interruptible_turn(
        &self,
        target: LeadTarget,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>>;

    /// Whether the open conversation `thread` runs ReviewQ's approved hooks now. A host that
    /// holds it without them is asked once to reload them first.
    fn hooks_live(&self, thread: AgentSessionId) -> BoxFuture<'_, Result<LiveHooks, Error>>;
}

/// What a host shows of ReviewQ's hooks in one open conversation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveHooks {
    /// The host holds the conversation, and it runs each of ReviewQ's hooks.
    Running,
    /// The host holds the conversation, and it does not run them even after a reload and a
    /// look after a pause.
    NotRunning,
    /// The host cannot show it: it does not hold the conversation, cannot be reached or
    /// cannot list one conversation's hooks. `predates_trust` when the conversation was
    /// created before ReviewQ last wrote the host's trust in its hooks, so it may have loaded
    /// them untrusted; false whenever either time is unknown.
    Unconfirmed { predates_trust: bool },
}

/// Resolves the companion's identity against the service-selected Claude profile.
pub trait ClaudeCompanion: AgentQuestions + PolledSend + Send + Sync {
    fn accepts_profile(&self, profile: &AbsolutePath) -> bool;
    fn inspect_lead(&self, session: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>>;
    /// Proves the lead conversation `context` names from the rows of its file, at the place
    /// the context names or wherever it is found, or names only that place while Claude Code
    /// has written the conversation nowhere. `NotFound` when the named file holds another
    /// conversation or folder, or no place is named and no file is found.
    fn prove(&self, context: ClaudeContext) -> BoxFuture<'_, Result<SessionProof, Error>>;
    fn prove_child(
        &self,
        root: TranscriptSession,
        child: ClaudeChild,
    ) -> BoxFuture<'_, Result<ProvenSubagent, Error>>;

    /// Opens a response channel for one witnessed native user question.
    fn open_question(
        &self,
        session: TranscriptSession,
        address: HeldQuestion,
        input: &[u8],
    ) -> Result<tokio::sync::oneshot::Receiver<ClaudeQuestionAnswers>, Error>;

    fn finish_question(
        &self,
        session: &TranscriptSession,
        address: &HeldQuestion,
        status: QuestionStatus,
        answer_digest: Option<ReportHash>,
    ) -> bool;
}

pub struct ClaudeContext {
    pub session_id: AgentSessionId,
    pub profile: AbsolutePath,
    pub cwd: AbsolutePath,
    pub transcript: Option<AbsolutePath>,
}

/// Opens or displays the terminal for an independently scoped native session.
pub trait NativeTerminal: Send + Sync {
    fn terminal(
        &self,
        session: TranscriptSession,
        open: bool,
    ) -> BoxFuture<'_, Result<TerminalHandoff, Error>>;
}

pub enum NativeLink {
    Linked(Snapshot<LeadTarget>),
    Ambiguous(Vec<String>),
}

/// Transactional operations for verified registration and message delivery.
pub trait LeadStore: Send + Sync {
    /// Returns the existing lead for an identical proven registration.
    fn register_lead(
        &self,
        actor: Actor,
        input: RegisterLead,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>>;

    /// Rechecks actor scope and confirms the exact run/session is its lead.
    fn lookup_lead(
        &self,
        actor: Actor,
        run_id: RunId,
        session_key: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>>;

    /// Reads the existing lead by originated provider/profile/native ID and exact cwd.
    fn lookup_native_lead(
        &self,
        binding: AgentBinding,
    ) -> BoxFuture<'_, Result<Snapshot<Option<LeadTarget>>, Error>>;

    /// Atomically stores the intent, scoped retry receipt and invalidation.
    fn admit_message(
        &self,
        actor: Actor,
        input: SubmitMessage,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>>;

    /// Reads a prior submission before resolving a new recipient among current leads.
    fn replay_message(
        &self,
        actor: Actor,
        input: MessageReplay,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DeliveryReceipt>>, Error>>;

    /// Reads only the initiating actor's receipt at the original address.
    fn read_receipt(
        &self,
        actor: Actor,
        target: SessionTarget,
        submission_id: SubmissionId,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>>;

    /// Scans due dispatch and reconciliation rows in ascending due time and ID order.
    ///
    /// Accepts 1 through `MAX_RECOVERY_LIMIT`. Start at None on startup or a new
    /// reconciliation pass. The last row's cursor continues the current pass.
    /// State is a hint; dispatch must first confirm queued state and acquire a fence.
    fn recoverable_deliveries(
        &self,
        provider: HostProvider,
        after: Option<DeliveryRecoveryCursor>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Vec<RecoverableDelivery>, Error>>;

    /// Earliest durable due time, including work whose backoff has not elapsed.
    fn next_delivery_due(
        &self,
        provider: HostProvider,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>>;

    /// Claims the service delivery ID in the exact expected recoverable state.
    fn claim_delivery(
        &self,
        delivery_id: DeliveryId,
        expected_state: RecoverableDeliveryState,
    ) -> BoxFuture<'_, Result<Option<DeliveryClaim>, Error>>;

    /// Rechecks the current dispatch fence and authority immediately before native I/O.
    fn authorize_dispatch(&self, claim: DeliveryClaim) -> BoxFuture<'_, Result<(), Error>>;

    /// Also checks live Codex input requests against the registered follow-up family.
    fn authorize_followup_dispatch(
        &self,
        claim: DeliveryClaim,
        pending_threads: Vec<AgentSessionId>,
    ) -> BoxFuture<'_, Result<(), Error>>;

    /// Fresh-source proof requirements for exactly one current automatic claim.
    fn workflow_requirements(
        &self,
        claim: &DeliveryClaim,
    ) -> BoxFuture<'_, Result<crate::sessions::readiness::ReadinessRequirements, Error>>;

    /// Commits a matching claim and fence. Started also requires its observed
    /// delivery ID to match the claim. A stale observation returns conflict.
    fn finish_delivery(
        &self,
        claim: DeliveryClaim,
        observation: DeliveryObservation,
    ) -> BoxFuture<'_, Result<DeliveryReceipt, Error>>;
}

impl LeadStore for Core {
    fn register_lead(
        &self,
        actor: Actor,
        input: RegisterLead,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| linking::register(tx, actor, input))
                .await
        })
    }

    fn lookup_lead(
        &self,
        actor: Actor,
        run_id: RunId,
        session_key: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    let target = queue::lead_for_run(tx, &run_id)?.ok_or(Error::NotFound)?;
                    if target.session_key() != &session_key {
                        return Err(Error::NotFound);
                    }
                    linking::allow_target(tx, &actor, &target)?;
                    snapshot(tx, target)
                })
                .await
        })
    }

    fn admit_message(
        &self,
        actor: Actor,
        input: SubmitMessage,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::admit(tx, actor, input))
                .await
        })
    }

    fn replay_message(
        &self,
        actor: Actor,
        input: MessageReplay,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DeliveryReceipt>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| delivery::replay(db, actor, input))
                .await
        })
    }

    fn lookup_native_lead(
        &self,
        binding: AgentBinding,
    ) -> BoxFuture<'_, Result<Snapshot<Option<LeadTarget>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    let target = linking::lead_for_agent_session(tx, binding.identity())?;
                    if let Some(target) = &target {
                        if target.binding() != &binding {
                            return Err(Error::Forbidden);
                        }
                        linking::allow_target(
                            tx,
                            &Actor::agent_session(binding.identity().clone()),
                            target,
                        )?;
                    }
                    snapshot(tx, target)
                })
                .await
        })
    }

    fn read_receipt(
        &self,
        actor: Actor,
        target: SessionTarget,
        submission_id: SubmissionId,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| delivery::read_receipt(tx, actor, target, submission_id))
                .await
        })
    }

    fn recoverable_deliveries(
        &self,
        provider: HostProvider,
        after: Option<DeliveryRecoveryCursor>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Vec<RecoverableDelivery>, Error>> {
        Box::pin(async move {
            if !(1..=MAX_RECOVERY_LIMIT).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            self.store()
                .read(move |tx| delivery::recoverable(tx, provider, after, limit))
                .await
        })
    }

    fn next_delivery_due(
        &self,
        provider: HostProvider,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| delivery::next_due(tx, provider))
                .await
        })
    }

    fn claim_delivery(
        &self,
        delivery_id: DeliveryId,
        expected_state: RecoverableDeliveryState,
    ) -> BoxFuture<'_, Result<Option<DeliveryClaim>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::claim(tx, delivery_id, expected_state))
                .await
        })
    }

    fn authorize_dispatch(&self, claim: DeliveryClaim) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    delivery::authorize_dispatch(tx, claim.clone())?;
                    delivery::mark_sent(tx, &claim)
                })
                .await
        })
    }

    fn authorize_followup_dispatch(
        &self,
        claim: DeliveryClaim,
        pending_threads: Vec<AgentSessionId>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    readiness::authorize_followup_dispatch(tx, claim.clone(), pending_threads)?;
                    delivery::mark_sent(tx, &claim)
                })
                .await
        })
    }

    fn workflow_requirements(
        &self,
        claim: &DeliveryClaim,
    ) -> BoxFuture<'_, Result<crate::sessions::readiness::ReadinessRequirements, Error>> {
        let claim = claim.clone();
        Box::pin(async move {
            self.store()
                .read(move |db| readiness::workflow_requirements(db, claim))
                .await
        })
    }

    fn finish_delivery(
        &self,
        claim: DeliveryClaim,
        observation: DeliveryObservation,
    ) -> BoxFuture<'_, Result<DeliveryReceipt, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::finish(tx, claim, observation))
                .await
        })
    }
}

/// Registers a verified Codex conversation in the current configured review scope.
pub async fn link_codex(
    core: &Core,
    source: &dyn ReviewListing,
    host: &dyn NativeHost,
    native_id: AgentSessionId,
    target: String,
) -> Result<NativeLink, Error> {
    let proof = host.prove(native_id).await?;
    if proof.binding.identity().provider() != HostProvider::Codex {
        return Err(Error::Forbidden);
    }
    link_proven(core, source, proof, target).await
}
