//! The agent contract: what core asks of each agent, and the values only those calls carry.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{DeliveryId, InputId, TurnId};
use reviewq_utils::fs::AbsolutePath;

use crate::Result;
use crate::hosts::identity::LeadTarget;
use crate::hosts::recovery::{
    Candidate, InterruptClaim, InterruptGuard, InterruptState, NativeFailure, RecoveryAuthorization,
};
use crate::hosts::{
    DeliveryObservation, DispatchGuard, HostActivity, MessageBody, NativeSessionMetadata,
    ObservedAsyncQuestion, QuestionAccess, QuestionAnswer, QuestionForm, ReportRef,
};
use crate::launch::{LaunchInput, LaunchProgress, NativeLaunchResult};
use crate::notifications::NativeOccurrence;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::identity::{AgentBinding, AgentIdentity};
use crate::providers::agents::transcript::LiveTranscript;
use crate::settings::NativeSkill;
use crate::transcripts::{FilePosition, TranscriptSession};
use crate::workflow::ReadyWorkflow;

/// One agent, built once and shared by every caller. An ability only some agents have is an
/// optional part, and `None` is the answer core acts on.
pub trait AgentProvider: Send + Sync {
    fn descriptor(&self) -> &'static AgentDescriptor;

    /// Models, skills and starting a session.
    fn launcher(&self) -> &dyn AgentLauncher;

    /// The questions a session asks.
    fn questions(&self) -> &dyn AgentQuestions;

    /// Stopping a session's turn.
    fn interrupts(&self) -> &dyn AgentInterrupts;

    /// Sending a message now, for an agent ReviewQ sends to directly.
    fn direct_send(&self) -> Option<&dyn DirectSend> {
        None
    }

    /// Handing a message over, for an agent whose plugin asks ReviewQ for it.
    fn polled_send(&self) -> Option<&dyn PolledSend> {
        None
    }

    /// Trusting ReviewQ's hooks, for an agent that must be told to.
    fn hook_trust(&self) -> Option<&dyn HookTrust> {
        None
    }

    /// Polling a session for what needs the person's attention.
    fn attention(&self) -> Option<&dyn AttentionPoll> {
        None
    }

    /// Resuming a session after a usage or capacity limit.
    fn recovery(&self) -> Option<&dyn LostSessionRecovery> {
        None
    }

    /// The reads of an agent that serves its transcript through its own connection.
    fn live_transcript(&self) -> Option<&dyn LiveTranscript> {
        None
    }
}

/// The models and skills a launch offers, and starting the session.
pub trait AgentLauncher: Send + Sync {
    /// The models and efforts the launch form offers for `checkout`.
    fn models(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>>>;

    /// The skills the agent offers in `checkout`.
    fn skills(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>>>;

    /// Starts a session, checking `progress` at each step that cannot be undone.
    fn launch(
        &self,
        input: LaunchInput,
        progress: LaunchProgress,
    ) -> BoxFuture<'_, NativeLaunchResult>;
}

/// The questions a session asks, and answering them.
pub trait AgentQuestions: Send + Sync {
    /// Whether this session's questions can be read here.
    fn supports_questions(&self, identity: &AgentIdentity) -> bool;

    /// The open questions, from `request` when the caller names one.
    fn questions(
        &self,
        access: QuestionAccess,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>>>;

    fn answer_question(&self, answer: QuestionAnswer) -> BoxFuture<'_, Result<QuestionForm>>;
}

/// Stopping a session's turn. The claim holds the turn and, for an agent launched as a job,
/// the job.
pub trait AgentInterrupts: Send + Sync {
    /// Stops the claimed turn.
    fn interrupt(&self, guard: InterruptGuard) -> BoxFuture<'_, Result<InterruptState>>;

    /// Whether the claimed turn has stopped.
    fn observe_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<bool>>;
}

/// Sending a message to a session now.
pub trait DirectSend: Send + Sync {
    /// Sends `body`; a failure is one of the observation's values.
    fn dispatch(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        body: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> BoxFuture<'_, DeliveryObservation>;

    /// Whether a sent message started a turn, read from `cursor` when the caller holds one.
    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        cursor: Option<String>,
        require_new_turn: bool,
        latest_only: bool,
    ) -> BoxFuture<'_, DeliveryObservation>;
}

/// Handing a message over to a session whose plugin asks ReviewQ for it.
pub trait PolledSend: Send + Sync {
    /// Where the session's transcript stands before the message is handed over.
    fn anchor(&self, session: TranscriptSession) -> BoxFuture<'_, Result<TranscriptAnchor>>;

    /// Finds the handed-over message in the transcript after `anchor`.
    fn confirm_prompt(
        &self,
        session: TranscriptSession,
        anchor: TranscriptAnchor,
        input: InputId,
        body: MessageBody,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Trusting ReviewQ's own hooks in the agent.
pub trait HookTrust: Send + Sync {
    /// Asks the agent to trust ReviewQ's own hooks in its home folder, and only those, and
    /// returns what it says of them. Cheap when nothing that decides trust changed since the
    /// last check. The agent logs a failure.
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval>>;
}

/// Polling one session for questions, permission prompts, failures and subagents.
pub trait AttentionPoll: Send + Sync {
    fn observe_attention(
        &self,
        tracked: TrackedSession,
    ) -> BoxFuture<'_, Result<Option<Attention>>>;
}

/// Resuming a session after a usage or capacity limit.
pub trait LostSessionRecovery: Send + Sync {
    fn prepare_recovery(
        &self,
        candidate: &Candidate,
    ) -> BoxFuture<'_, Result<(RecoveryAuthorization, ReadyWorkflow)>>;
}

/// What the agent proves of one session: who it is, where its transcript is, and what it is
/// doing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionProof {
    pub binding: AgentBinding,
    pub source: Option<AbsolutePath>,
    pub activity: Option<HostActivity>,
    pub metadata: NativeSessionMetadata,
}

/// A tool call the agent shows still running in the lead's session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveCall {
    pub lead: LeadTarget,
    pub turn_id: TurnId,
    pub call_id: String,
    pub source_generation: String,
    pub source_position: u64,
    pub request_entry_id: Option<InputId>,
}

/// A model the launch form offers, with its efforts.
pub struct Model {
    pub id: String,
    pub label: String,
    pub is_default: bool,
    pub default_effort: Option<String>,
    pub efforts: Vec<String>,
}

/// A skill an agent offers in a checkout, with its description when it is fit to show.
pub struct SkillOption {
    pub skill: NativeSkill,
    pub description: Option<String>,
}

impl SkillOption {
    /// Keeps `description` only when it is not blank, at most 2 KiB, and free of control
    /// characters other than line breaks and tabs.
    pub fn new(skill: NativeSkill, description: Option<String>) -> Self {
        Self {
            skill,
            description: description.filter(|text| {
                !text.trim().is_empty()
                    && text.len() <= 2048
                    && !text.chars().any(|character| {
                        character.is_control() && !matches!(character, '\n' | '\r' | '\t')
                    })
            }),
        }
    }
}

/// One session an attention poll reads.
pub struct TrackedSession {
    pub session: TranscriptSession,
    pub known_failure: Option<TurnId>,
    pub child_cursor: Option<NativeChildCursor>,
    pub started_at_ms: i64,
    pub questions: Vec<ObservedAsyncQuestion>,
    /// The session is its run's lead, and the run has an open pass that is not waiting, or
    /// unpublished records on a published version and no pass: whether the lead is idle can
    /// change what settling does. Only then does an agent read the saved turns of a thread
    /// its connection has not loaded to tell whether it is idle; otherwise such a thread is
    /// unknown.
    pub idle_decides: bool,
}

/// Where the next read of a session's subagents starts.
pub struct NativeChildCursor {
    pub cursor: String,
    pub archived: bool,
}

/// The subagents one poll found, each proven, and where the next poll starts.
pub struct DiscoveredChildren {
    pub children: Vec<SessionProof>,
    pub next: Option<NativeChildCursor>,
}

/// What one attention poll found in a session.
pub struct Attention {
    pub activity: Option<HostActivity>,
    pub metadata: NativeSessionMetadata,
    pub children: Option<DiscoveredChildren>,
    pub terminal_failure: Option<TurnId>,
    pub recoverable: Option<NativeFailure>,
    pub events: Vec<NativeOccurrence>,
    pub async_questions: Vec<ObservedAsyncQuestion>,
}

/// What asking an agent to trust ReviewQ's own hooks found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookApproval {
    /// The agent now trusts this many hooks it did not trust before.
    Approved(usize),
    /// The agent already trusted every hook of ReviewQ's it lists.
    AlreadyTrusted,
    /// The agent lists no hook of ReviewQ's.
    NotListed,
    /// This version of the agent cannot say or record which hooks it trusts.
    Unsupported,
}

/// Where a session's transcript file stood before a polled message was handed over, so that
/// the message can be found after it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptAnchor {
    pub source_generation: String,
    pub file: FilePosition,
}
