//! Lifecycle observations from the exact registered Claude companion.

use std::collections::BTreeMap;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::DeliveryFence;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, InputId, ReportHash, SessionKey, TurnId};
use reviewq_utils::fs::AbsolutePath;
use sha2::{Digest, Sha256};

use super::{ClaudeContext, DeliveryClaim, HostActivity, ObservedInput};
use crate::Error;
use crate::access::Actor;
use crate::events::Snapshot;
use crate::history::{FilePosition, HistorySession};
use crate::hosts::identity::{LeadTarget, NativeBinding, SessionTarget};
use crate::workflow::ReadyWorkflow;

mod process;
pub use process::ClaudeHost;

pub struct ClaudeHeartbeat {
    pub generation: String,
    pub sequence: u64,
    pub activity: Option<HostActivity>,
    pub turn: Option<TurnId>,
    pub step: Option<u64>,
    pub question_id: Option<InputId>,
    pub latest_prompt: Option<InputId>,
    pub latest_prompt_turn: Option<TurnId>,
    pub latest_prompt_manual: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The process hosting the session, as the heartbeat helper named its parent.
    pub host: Option<ClaudeHost>,
    /// The SHA-256 of the companion proof the report carried, which its generation's first
    /// report registers and every later report and plugin request must match.
    pub proof: [u8; 32],
}

impl ClaudeHeartbeat {
    pub fn validate(&self) -> Result<(), Error> {
        if self.generation.len() != 32
            || !self
                .generation
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.sequence == 0
            || self.sequence > 9_007_199_254_740_991
            || (self.latest_prompt_manual && self.latest_prompt_turn.is_none())
            || self
                .model
                .as_ref()
                .is_some_and(|value| !setting(value, 128))
            || self
                .effort
                .as_ref()
                .is_some_and(|value| !setting(value, 64))
            || self.host.as_ref().is_some_and(|host| !host.is_valid())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(())
    }
}

pub struct ClaudeHeartbeatResult {
    pub label: String,
}

#[derive(Clone, Eq, PartialEq)]
pub struct ClaudeQuestionAddress {
    pub generation: String,
    pub turn: TurnId,
    pub assistant: InputId,
    pub call: InputId,
}

pub type ClaudeQuestionAnswers = BTreeMap<String, String>;

/// Exact canonical native result, independent of JSON field order.
pub fn claude_answer_digest(answers: &ClaudeQuestionAnswers) -> Option<ReportHash> {
    if !(1..=4).contains(&answers.len()) {
        return None;
    }
    let mut digest = Sha256::new();
    for (prompt, answer) in answers {
        if prompt.is_empty() || prompt.len() > 8192 || answer.is_empty() || answer.len() > 8192 {
            return None;
        }
        for field in [prompt, answer] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
    }
    Some(ReportHash::from_sha256(digest.finalize().into()))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeOffer {
    pub id: DeliveryId,
    pub fence: DeliveryFence,
    pub generation: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeAnchor {
    pub source_generation: String,
    pub file: FilePosition,
}

#[derive(Clone, Debug)]
pub struct ClaudeSend {
    pub claim: DeliveryClaim,
    pub anchor: Option<ClaudeAnchor>,
    pub ready: Option<ReadyWorkflow>,
}

#[derive(Clone)]
pub struct ClaudeTurnResult {
    pub turn: TurnId,
    pub generation: String,
    pub normal: bool,
}

pub struct ClaudeWorkflowContext {
    pub session: HistorySession,
    pub active_turn: Option<TurnId>,
    pub active_prompt: Option<InputId>,
    pub idle: bool,
    pub request: Option<InputId>,
    pub ready: Option<ReadyWorkflow>,
    pub terminal: Option<ClaudeTurnResult>,
}

pub trait ClaudeWorkflowStore: Send + Sync {
    fn claude_workflow_context(
        &self,
        lead: LeadTarget,
        turn: Option<TurnId>,
    ) -> BoxFuture<'_, Result<ClaudeWorkflowContext, Error>>;

    fn record_claude_turn(
        &self,
        lead: LeadTarget,
        result: ClaudeTurnResult,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub struct ClaudeChild {
    pub generation: String,
    pub sequence: u64,
    pub id: AgentSessionId,
    pub parent: Option<AgentSessionId>,
    pub cwd: AbsolutePath,
    pub activity: super::HostActivity,
    pub metadata: super::NativeSessionMetadata,
}

pub struct ProvenClaudeChild {
    pub generation: String,
    pub sequence: u64,
    pub binding: NativeBinding,
    pub parent: Option<AgentSessionId>,
    pub source: AbsolutePath,
    pub activity: super::HostActivity,
    pub metadata: super::NativeSessionMetadata,
}

pub enum ClaudeClassicEvent {
    PermissionPending,
    /// Claude began or finished displaying a message, which the session's history shows.
    Display,
    Disconnected {
        generation: String,
    },
}

pub trait ClaudeStore: Send + Sync {
    fn fence_claude_question(
        &self,
        lead: LeadTarget,
        address: ClaudeQuestionAddress,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn claude_companion_available(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>, Error>>;

    fn pending_claude_launch(&self, context: ClaudeContext) -> BoxFuture<'_, Result<bool, Error>>;

    fn record_claude_classic(
        &self,
        lead: LeadTarget,
        event: ClaudeClassicEvent,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn record_claude_child(
        &self,
        lead: LeadTarget,
        child: ProvenClaudeChild,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn offer_claude_delivery(
        &self,
        lead: LeadTarget,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<ClaudeOffer>, Error>>;

    fn claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
    ) -> BoxFuture<'_, Result<ClaudeSend, Error>>;

    fn authorize_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        anchor: ClaudeAnchor,
        checked_workflow: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim, Error>>;

    fn replay_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        outcome: ClaudeDeliveryAck,
    ) -> BoxFuture<'_, Result<bool, Error>>;

    fn finish_claude_delivery(
        &self,
        lead: LeadTarget,
        offer: ClaudeOffer,
        result: ClaudeDeliveryResult,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn record_claude_heartbeat(
        &self,
        lead: LeadTarget,
        observation: ClaudeHeartbeat,
    ) -> BoxFuture<'_, Result<Snapshot<ClaudeHeartbeatResult>, Error>>;

    /// Admits a request of the Claude plugin for `session` when `proof`, the SHA-256 of the
    /// proof it carried, is the one the session's companion registered. A session ReviewQ does
    /// not store is admitted, so the call gets its own answer for that. With `admit_gone`, so is
    /// a session whose companion is gone or was never stored. Fails with `Unauthorized`
    /// otherwise, a stored session with no companion included.
    fn prove_claude_companion(
        &self,
        session: SessionKey,
        proof: Option<[u8; 32]>,
        admit_gone: bool,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub enum ClaudeDeliveryAck {
    Deferred,
    Dropped,
    Started(ObservedInput),
}

pub enum ClaudeDeliveryResult {
    Deferred,
    Dropped,
    Started {
        anchor: ClaudeAnchor,
        input: ObservedInput,
    },
    Uncertain,
}

fn setting(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
