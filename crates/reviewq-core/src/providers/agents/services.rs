//! What an agent may call back: the handles core gives an agent when it builds it. Each
//! handle runs its work inside core's own reads and writes.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{SessionKey, TurnId};
use reviewq_store::WriteTransaction;
use rusqlite::Transaction;

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::TranscriptAnchor;
use crate::sessions::identity::LeadTarget;
use crate::sessions::readiness::ReadyWorkflow;
use crate::sessions::{
    ClaudeContext, ClaudeWorkflowContext, DeliveryClaim, HeldQuestion, LeaseAck, LeaseOffer,
    LeaseOutcome, LeaseSend, PresenceEvent, PresenceReply, PresenceReport, ProvenSubagent,
    TurnResult,
};
use crate::{Core, Result};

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

    fn record_claude_child(
        &self,
        lead: LeadTarget,
        child: ProvenSubagent,
    ) -> BoxFuture<'_, Result<()>>;
}

/// A session's presence: the reports of the agent's plugin, its turns and events, and what
/// core holds of it.
pub trait Presence: Send + Sync {
    fn claude_workflow_context(
        &self,
        lead: LeadTarget,
        turn: Option<TurnId>,
    ) -> BoxFuture<'_, Result<ClaudeWorkflowContext>>;

    fn record_turn(&self, lead: LeadTarget, result: TurnResult) -> BoxFuture<'_, Result<()>>;

    fn claude_companion_available(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>>>;

    fn event(&self, lead: LeadTarget, event: PresenceEvent) -> BoxFuture<'_, Result<()>>;

    fn report(
        &self,
        lead: LeadTarget,
        observation: PresenceReport,
    ) -> BoxFuture<'_, Result<Snapshot<PresenceReply>>>;

    /// Admits a request of the agent's plugin for `session` when `proof`, the SHA-256 of the
    /// proof it carried, is the one the session's presence registered. A session ReviewQ does
    /// not store is admitted, so the call gets its own answer for that. With `admit_gone`, so
    /// is a session whose presence is gone or was never stored. Fails with `Unauthorized`
    /// otherwise, a stored session with no presence included.
    fn prove_claude_companion(
        &self,
        session: SessionKey,
        proof: Option<[u8; 32]>,
        admit_gone: bool,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Leases on the messages a polling agent's plugin asks for.
pub trait Polling: Send + Sync {
    fn offer(
        &self,
        lead: LeadTarget,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<LeaseOffer>>>;

    fn claude_delivery(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
    ) -> BoxFuture<'_, Result<LeaseSend>>;

    fn authorize_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        anchor: TranscriptAnchor,
        checked_workflow: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim>>;

    fn replay_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        outcome: LeaseAck,
    ) -> BoxFuture<'_, Result<bool>>;

    fn finish(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        result: LeaseOutcome,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Questions an agent's hook holds open until they are answered.
pub trait QuestionCallbacks: Send + Sync {
    fn fence_claude_question(
        &self,
        lead: LeadTarget,
        address: HeldQuestion,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<()>>;
}
