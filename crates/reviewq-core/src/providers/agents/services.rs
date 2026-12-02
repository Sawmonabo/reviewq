//! What an agent may call back: the handles core gives an agent when it builds it. Each
//! handle runs its work inside core's own reads and writes.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{SessionKey, TurnId};

use crate::Result;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::hosts::identity::LeadTarget;
use crate::hosts::{
    ClaudeClassicEvent, ClaudeContext, ClaudeDeliveryAck, ClaudeDeliveryResult, ClaudeHeartbeat,
    ClaudeHeartbeatResult, ClaudeOffer, ClaudeQuestionAddress, ClaudeSend, ClaudeTurnResult,
    ClaudeWorkflowContext, DeliveryClaim, ProvenClaudeChild,
};
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::TranscriptAnchor;
use crate::workflow::ReadyWorkflow;

/// The handles an agent may call back.
#[derive(Clone)]
pub struct AgentServices {
    pub sessions: Arc<dyn SessionCallbacks>,
    pub presence: Arc<dyn Presence>,
    pub polling: Arc<dyn Polling>,
    pub questions: Arc<dyn QuestionCallbacks>,
}

/// Sessions an agent's own routes report: launches waiting to be claimed and subagents.
pub trait SessionCallbacks: Send + Sync {
    /// Whether a launch made in the last 30 seconds, in the context's folder and home folder,
    /// may still become the context's session.
    fn pending_claude_launch(&self, context: ClaudeContext) -> BoxFuture<'_, Result<bool>>;

    fn record_claude_child(
        &self,
        lead: LeadTarget,
        child: ProvenClaudeChild,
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

    fn record_claude_turn(
        &self,
        lead: LeadTarget,
        result: ClaudeTurnResult,
    ) -> BoxFuture<'_, Result<()>>;

    fn claude_companion_available(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>>>;

    fn record_claude_classic(
        &self,
        lead: LeadTarget,
        event: ClaudeClassicEvent,
    ) -> BoxFuture<'_, Result<()>>;

    fn record_claude_heartbeat(
        &self,
        lead: LeadTarget,
        observation: ClaudeHeartbeat,
    ) -> BoxFuture<'_, Result<Snapshot<ClaudeHeartbeatResult>>>;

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
    fn offer_claude_delivery(
        &self,
        lead: LeadTarget,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<ClaudeOffer>>>;

    fn claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
    ) -> BoxFuture<'_, Result<ClaudeSend>>;

    fn authorize_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        anchor: TranscriptAnchor,
        checked_workflow: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim>>;

    fn replay_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        outcome: ClaudeDeliveryAck,
    ) -> BoxFuture<'_, Result<bool>>;

    fn finish_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        result: ClaudeDeliveryResult,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Questions an agent's hook holds open until they are answered.
pub trait QuestionCallbacks: Send + Sync {
    fn fence_claude_question(
        &self,
        lead: LeadTarget,
        address: ClaudeQuestionAddress,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<()>>;
}
