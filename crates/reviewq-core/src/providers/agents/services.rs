//! What an agent may call back: the handles core gives an agent when it builds it. Each
//! handle runs its work inside core's own reads and writes.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_store::WriteTransaction;
use rusqlite::Transaction;

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::TranscriptAnchor;
use crate::sessions::identity::LeadTarget;
use crate::sessions::readiness::ReadyWorkflow;
use crate::sessions::{
    AgentWrite, ClaudeContext, DeliveryClaim, HeldQuestion, LeaseAck, LeaseOffer, LeaseOutcome,
    LeaseSend, PermissionChange, PermissionPresence, PolledMessage, PresenceEvent, PresenceReply,
    PresenceReport, PresenceSteps, ProvenSubagent, TurnResult,
};
use crate::transcripts::TranscriptSession;
use crate::{Core, Result, settings};

/// The handles an agent may call back.
#[derive(Clone)]
pub struct AgentServices {
    pub sessions: Arc<dyn SessionCallbacks>,
    pub presence: Arc<dyn Presence>,
    pub polling: Arc<dyn Polling>,
    pub questions: Arc<dyn QuestionCallbacks>,
    pub store: AgentStore,
}

/// The store's ordinary read and write, handed to an agent for the rows of its own tables.
#[derive(Clone)]
pub struct AgentStore(Core);

impl AgentStore {
    pub fn new(core: &Core) -> Self {
        Self(core.clone())
    }

    /// One read in the store's read transaction.
    pub async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    {
        self.0.store().read(f).await
    }

    /// One write in the store's write transaction; what it changed is announced after commit.
    pub async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTransaction<'_>) -> Result<T> + Send + 'static,
    {
        self.0.store().write(f).await
    }
}

/// Sessions an agent's own routes report: launches waiting to be claimed and subagents.
pub trait SessionCallbacks: Send + Sync {
    /// Whether a launch made in the last 30 seconds, in the context's folder and home folder,
    /// may still become the context's session.
    fn pending_claude_launch(&self, context: ClaudeContext) -> BoxFuture<'_, Result<bool>>;

    fn record_subagent(&self, lead: LeadTarget, child: ProvenSubagent)
    -> BoxFuture<'_, Result<()>>;
}

/// A session's presence: the reports of the agent's plugin, its turns and events, and what
/// core holds of it. Each write takes the agent's own half as an `AgentWrite` it runs inside.
pub trait Presence: Send + Sync {
    /// Records that the lead's turn finished; `write` clears the agent's own copy of the
    /// turn's permission prompt.
    fn record_turn(
        &self,
        lead: LeadTarget,
        result: TurnResult,
        write: AgentWrite<()>,
    ) -> BoxFuture<'_, Result<()>>;

    fn claude_companion_available(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>>>;

    fn event(&self, lead: LeadTarget, event: PresenceEvent) -> BoxFuture<'_, Result<()>>;

    /// A permission prompt the agent reports; `write` stores it in the agent's own row.
    fn permission(
        &self,
        lead: LeadTarget,
        write: AgentWrite<PermissionChange, PermissionPresence>,
    ) -> BoxFuture<'_, Result<()>>;

    /// One report of the lead's presence, with the agent's own steps run inside its write.
    fn report(
        &self,
        lead: LeadTarget,
        report: PresenceReport,
        steps: PresenceSteps,
    ) -> BoxFuture<'_, Result<Snapshot<PresenceReply>>>;
}

/// Leases on the messages a polling agent's plugin asks for.
pub trait Polling: Send + Sync {
    fn offer(
        &self,
        lead: LeadTarget,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<LeaseOffer>>>;

    /// The offered lease and its message, as the plugin's check reads it.
    fn lease(&self, lead: LeadTarget, offer: LeaseOffer) -> BoxFuture<'_, Result<LeaseSend>>;

    /// Authorizes the offered lease at `anchor`, where the transcript stood before the message
    /// is handed over, when the ready settings are still `checked`.
    fn authorize_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        anchor: TranscriptAnchor,
        checked: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim>>;

    /// The plugin's check before it hands the offered message over: the readiness the message
    /// needs, where the lead's transcript stands, and the message with its report reference
    /// and settings.
    fn authorize<'a>(
        &'a self,
        sources: &'a settings::State,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
    ) -> BoxFuture<'a, Result<PolledMessage>>;

    /// Whether `ack` repeats how the lease already finished.
    fn replay_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        ack: LeaseAck,
    ) -> BoxFuture<'_, Result<bool>>;

    /// How the plugin's send of the leased message ended; a start is first found in the lead's
    /// transcript.
    fn finish(
        &self,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
        outcome: LeaseOutcome,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Questions an agent's hook holds open until they are answered.
pub trait QuestionCallbacks: Send + Sync {
    fn fence(
        &self,
        lead: LeadTarget,
        address: HeldQuestion,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<()>>;
}
