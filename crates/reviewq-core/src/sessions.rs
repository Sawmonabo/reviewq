//! Agent sessions: linking a lead, its presence, delivery of messages to it, its questions,
//! recovery and interrupts, and the ports each agent provides for them.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::sessions::{QuestionState, TerminalHandoff};
use reviewq_protocol::ids::{AgentSessionId, ReportHash, TurnId};
use reviewq_store::events::Topic;
use reviewq_store::{Schema, SqlFunctions};
use reviewq_utils::fs::AbsolutePath;

use crate::events::Snapshot;
use crate::providers::agents::provider::{
    AgentInterrupts, AgentQuestions, DirectSend, HookTrust, PolledSend, SessionProof,
};
use crate::providers::agents::transcript::LiveTranscript;
use crate::providers::git_hosting::provider::ReviewListing;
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
};
pub use linking::{
    HookSession, RegisterLead, SelectedLead, authorize_registration, lead_for_run,
    lead_of_registered_session, link_proven, register_proven, run_lead, runs_with_subagent,
    subagent_recordings,
};
pub use messages::{
    MAX_MESSAGE_HISTORY_PAGE, MessageAttachment, MessageBody, MessageHistory, MessagePosition,
    MessagePurpose, MessageReplay, RecordedMessage, RecordedPurpose, ReportQuote, ReportRef,
    SubmitMessage, display_message_id,
};
pub use polling::{LeaseAck, LeaseOffer, LeaseOutcome, LeaseSend, PollingLeaseState};
pub use presence::{PresenceEvent, WATCH_TICK};
pub use questions::{
    AsyncQuestionDispatch, ObservedAgentQuestion, Question, QuestionAccess, QuestionAdmission,
    QuestionAnchor, QuestionAnswer, QuestionForm, QuestionKey, QuestionOption, QuestionReceipt,
    answer_digest, request_id, visible,
};
pub use session_state::{HostActivity, SessionMetadata, SessionState};
pub use subagents::{ClaudeChild, ProvenSubagent};
pub use turns::{HeldQuestion, TurnResult};

pub(crate) use linking::{ReadScope, authorize_run, scope, session_in_run};

mod callbacks;
mod claude;
mod delivery;
pub mod identity;
pub mod interrupt;
pub(crate) mod linking;
pub mod messages;
pub(crate) mod polling;
pub(crate) mod presence;
pub mod questions;
pub mod readiness;
pub mod recovery;
mod run_detail;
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

/// What sessions does for a caller: the routes' and the agent tools' bodies, over the running
/// core.
#[derive(Clone, Copy)]
pub struct Sessions<'a> {
    core: &'a Core,
}

impl Core {
    pub fn sessions(&self) -> Sessions<'_> {
        Sessions { core: self }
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
        status: QuestionState,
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

/// Registers a verified Codex conversation in the current configured review scope.
pub async fn link_codex(
    core: &Core,
    source: &dyn ReviewListing,
    host: &dyn NativeHost,
    native_id: AgentSessionId,
    target: String,
) -> Result<Snapshot<LeadTarget>, Error> {
    let proof = host.prove(native_id).await?;
    if proof.binding.identity().provider() != HostProvider::Codex {
        return Err(Error::Forbidden);
    }
    link_proven(core, source, proof, target).await
}
