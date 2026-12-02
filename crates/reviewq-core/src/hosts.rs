//! Lead registration, durable admission and claimed native delivery ports.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::{DeliveryFence, Revision};
use reviewq_protocol::ids::{
    AgentSessionId, DeliveryId, InputId, ReceiptId, ReportHash, ReviewId, RunId, SessionKey,
    SubmissionId, TurnId,
};
use reviewq_store::events::Topic;
use reviewq_utils::fs::AbsolutePath;

use crate::Error;
use crate::access::Actor;
use crate::events::Snapshot;
use crate::history::{HistorySession, NativeHistoryPage, NativePosition};
use crate::hosts::identity::{HostProvider, LeadTarget, NativeBinding, SessionTarget};
use crate::queue::{ReviewLookup, ReviewSource};
use crate::sources::{ProjectHistoryStore, ReviewResolution, ReviewSourceReader, resolve_review};
use crate::workspace::WorkspaceStore;

mod claude;
pub mod identity;
mod messages;
mod questions;
mod registration;
pub use registration::{authorize_registration, register_proven};
pub mod recovery;
mod work;

pub use claude::{
    ClaudeAnchor, ClaudeChild, ClaudeClassicEvent, ClaudeDeliveryAck, ClaudeDeliveryResult,
    ClaudeHeartbeat, ClaudeHeartbeatResult, ClaudeHost, ClaudeOffer, ClaudeQuestionAddress,
    ClaudeQuestionAnswers, ClaudeSend, ClaudeStore, ClaudeTurnResult, ClaudeWorkflowContext,
    ClaudeWorkflowStore, ProvenClaudeChild, claude_answer_digest,
};
pub use messages::{
    MAX_MESSAGE_HISTORY_PAGE, MessageAttachment, MessageHistory, MessageHistoryStore,
    MessagePosition, RecordedMessage, RecordedPurpose,
};
pub use questions::{
    AsyncQuestionDispatch, ObservedAsyncQuestion, Question, QuestionAccess, QuestionAdmission,
    QuestionAnchor, QuestionAnswer, QuestionForm, QuestionKey, QuestionMode, QuestionOption,
    QuestionReceipt, QuestionStatus, QuestionStore, QuestionsPort, answer_digest,
};
pub use work::{
    DELIVERY_LIMIT, DispatchGuard, FollowupResume, receipt, recover_delivery, send_message,
};

const MAX_MESSAGE_CHARACTERS: usize = 12_000;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// Maximum size of a startup delivery scan page.
pub const MAX_RECOVERY_LIMIT: u16 = 128;
/// A committed change to the delivery outbox, which wakes the delivery dispatcher.
pub const DELIVERY: Topic = Topic::new("hosts.delivery");

/// Read-only provider proof of the exact native conversation and working directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostProof {
    pub binding: NativeBinding,
    pub source: Option<AbsolutePath>,
    pub activity: Option<HostActivity>,
    pub metadata: NativeSessionMetadata,
}

/// Bounded presentation facts observed from the exact native session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NativeSessionMetadata {
    pub name: Option<String>,
    pub status: Option<String>,
    pub started_at_ms: Option<i64>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostActivity {
    pub phase: HostPhase,
    pub has_questions: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostPhase {
    Idle,
    Working,
    Blocked,
    Failed,
}

pub trait NativeHost: QuestionsPort + Send + Sync {
    fn prove(&self, native_id: AgentSessionId) -> BoxFuture<'_, Result<HostProof, Error>>;
    fn history(
        &self,
        target: HistorySession,
        position: NativePosition,
        limit: u16,
    ) -> BoxFuture<'_, Result<NativeHistoryPage, Error>>;
    fn history_content(
        &self,
        _target: HistorySession,
        _reference: crate::history::RpcContentRef,
        _offset: u64,
        _limit: u32,
    ) -> BoxFuture<'_, Result<crate::history::NativeContent, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_document(
        &self,
        _target: HistorySession,
        _reference: crate::history::RpcContentRef,
        _query: crate::history::document::Query,
    ) -> BoxFuture<'_, Result<crate::history::document::Window, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_stamp(
        &self,
        _target: HistorySession,
    ) -> BoxFuture<'_, Result<crate::history::NativeRpcStamp, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_search_stamp(
        &self,
        target: HistorySession,
    ) -> BoxFuture<'_, Result<crate::history::NativeRpcStamp, Error>> {
        self.history_stamp(target)
    }

    fn history_search(
        &self,
        _target: HistorySession,
        _input: crate::history::search::rpc::RpcSearchQuery,
    ) -> BoxFuture<'_, Result<crate::history::search::rpc::RpcSearchPage, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_signals(
        &self,
        _target: HistorySession,
        _file: Option<(AbsolutePath, crate::history::SourceAnchor)>,
        _generation: String,
    ) -> BoxFuture<
        '_,
        Result<Option<tokio::sync::broadcast::Receiver<crate::history::NativeLiveSignal>>, Error>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn history_plan(
        &self,
        _target: HistorySession,
    ) -> BoxFuture<'_, Result<crate::history::NativePlan, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_navigation(
        &self,
        _target: HistorySession,
        _query: crate::history::NavigationQuery,
    ) -> BoxFuture<'_, Result<crate::history::NativeNavigation, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn history_around(
        &self,
        _target: HistorySession,
        _id: InputId,
        _anchor: Option<(NativePosition, String)>,
        _limit: u16,
    ) -> BoxFuture<'_, Result<NativeHistoryPage, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn interruptible_turn(
        &self,
        target: LeadTarget,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>>;

    fn observe_interrupt(
        &self,
        _target: LeadTarget,
        _turn: TurnId,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async { Ok(false) })
    }

    fn interrupt_managed(
        &self,
        _target: LeadTarget,
        _turn: TurnId,
    ) -> BoxFuture<'_, Result<recovery::InterruptState, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn dispatch(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        text: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = DeliveryObservation> + Send + '_>>;
    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        cursor: Option<String>,
        require_new_turn: bool,
        latest_only: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = DeliveryObservation> + Send + '_>>;

    /// Asks the host to trust ReviewQ's own hooks in its profile, and only those, and returns
    /// what the host says of them. Cheap when nothing that decides trust changed since the
    /// last check. The host logs a failure.
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval, Error>>;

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

/// What asking a host to trust ReviewQ's own hooks found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookApproval {
    /// The host now trusts this many hooks it did not trust before.
    Approved(usize),
    /// The host already trusted every hook of ReviewQ's it lists.
    AlreadyTrusted,
    /// The host lists no hook of ReviewQ's.
    NotListed,
    /// This host version cannot say or record which hooks it trusts.
    Unsupported,
}

/// Resolves the companion's identity against the service-selected Claude profile.
pub trait ClaudeCompanion: QuestionsPort + Send + Sync {
    fn accepts_profile(&self, profile: &AbsolutePath) -> bool;
    fn inspect_lead(&self, session: AgentSessionId) -> BoxFuture<'_, Result<HostProof, Error>>;
    /// Proves the lead conversation `context` names from the rows of its file, at the place
    /// the context names or wherever it is found, or names only that place while Claude Code
    /// has written the conversation nowhere. `NotFound` when the named file holds another
    /// conversation or folder, or no place is named and no file is found.
    fn prove(&self, context: ClaudeContext) -> BoxFuture<'_, Result<HostProof, Error>>;
    fn prove_child(
        &self,
        root: HistorySession,
        child: ClaudeChild,
    ) -> BoxFuture<'_, Result<ProvenClaudeChild, Error>>;
    fn anchor(&self, session: HistorySession) -> BoxFuture<'_, Result<ClaudeAnchor, Error>>;
    fn confirm_prompt(
        &self,
        session: HistorySession,
        anchor: ClaudeAnchor,
        entry: InputId,
        text: MessageBody,
    ) -> BoxFuture<'_, Result<(), Error>>;

    /// Opens a response channel for one witnessed native user question.
    fn open_question(
        &self,
        session: HistorySession,
        address: ClaudeQuestionAddress,
        input: &[u8],
    ) -> Result<tokio::sync::oneshot::Receiver<ClaudeQuestionAnswers>, Error>;

    fn finish_question(
        &self,
        session: &HistorySession,
        address: &ClaudeQuestionAddress,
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
        session: HistorySession,
        open: bool,
    ) -> BoxFuture<'_, Result<TerminalHandoff, Error>>;
}

pub enum TerminalHandoff {
    Command { command: String, opened: bool },
    Instruction(TerminalInstruction),
}

pub enum TerminalInstruction {
    RestoreCheckout,
    ConfigureProvider,
    ForegroundClaude,
    InspectParent,
}

pub enum NativeLink {
    Linked(Snapshot<LeadTarget>),
    Ambiguous(Vec<String>),
}

/// Registers a verified Codex conversation in the current configured review scope.
pub async fn link_codex(
    store: &(impl WorkspaceStore + LeadStore + ReviewLookup + ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    host: &dyn NativeHost,
    native_id: AgentSessionId,
    target: String,
) -> Result<NativeLink, Error> {
    let proof = host.prove(native_id).await?;
    if proof.binding.identity().provider() != HostProvider::Codex {
        return Err(Error::Forbidden);
    }
    link_proven(store, source, proof, target).await
}

/// Links either provider using its independently verified native identity, to the review the
/// app already holds for `target` when it holds exactly one, otherwise to what the source
/// resolves.
pub async fn link_proven(
    store: &(impl WorkspaceStore + LeadStore + ReviewLookup + ProjectHistoryStore + ?Sized),
    source: &dyn ReviewSourceReader,
    proof: HostProof,
    target: String,
) -> Result<NativeLink, Error> {
    let workspace = store
        .workspace_context(Actor::local_operator())
        .await?
        .value;
    let review = match resolve_review(store, source, workspace.projects, target).await? {
        ReviewResolution::Found(review) => review,
        ReviewResolution::Ambiguous(urls) => return Ok(NativeLink::Ambiguous(urls)),
    };
    register_proven(store, proof, review, workspace.revision)
        .await
        .map(NativeLink::Linked)
}

/// The provider-verified review and lead to register in one transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisterLead {
    pub expected_settings: Revision,
    pub review: ReviewSource,
    pub provider: HostProvider,
    pub profile: AbsolutePath,
    pub native_id: AgentSessionId,
    pub session_key: SessionKey,
    pub cwd: AbsolutePath,
    pub native_source: Option<AbsolutePath>,
    pub activity: Option<HostActivity>,
    pub metadata: NativeSessionMetadata,
}

/// A user message admitted to the native outbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmitMessage {
    pub target: LeadTarget,
    pub submission_id: SubmissionId,
    pub text: MessageBody,
    pub purpose: MessagePurpose,
    pub report_ref: Option<ReportRef>,
}

/// A retry may omit the session when its first submission selected a sole lead.
pub struct MessageReplay {
    pub review: ReviewId,
    pub session: Option<SessionKey>,
    pub submission: SubmissionId,
    pub text: MessageBody,
    pub report: Option<ReportRef>,
}

impl SubmitMessage {
    pub fn user_input(
        target: LeadTarget,
        submission_id: SubmissionId,
        text: MessageBody,
        report_ref: Option<ReportRef>,
    ) -> Self {
        Self {
            target,
            submission_id,
            text,
            purpose: if report_ref.is_some() {
                MessagePurpose::ReportFeedback
            } else {
                MessagePurpose::User
            },
            report_ref,
        }
    }
}

/// The original, bounded user message. Whitespace is preserved byte-for-byte.
#[derive(Clone, Eq, PartialEq)]
pub struct MessageBody(Box<str>);

impl MessageBody {
    pub fn new(value: &str) -> Result<Self, Error> {
        if value.is_empty()
            || value.chars().take(MAX_MESSAGE_CHARACTERS + 1).count() > MAX_MESSAGE_CHARACTERS
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Self(value.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for MessageBody {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("MessageBody(<private>)")
    }
}

/// The purpose of a durable lead message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessagePurpose {
    User,
    ReportFeedback,
    Publication,
    ThreadFollowup,
    CodexRecovery,
}

impl MessagePurpose {
    pub fn requires_new_turn(self) -> bool {
        matches!(
            self,
            Self::Publication | Self::ThreadFollowup | Self::CodexRecovery
        )
    }
}

/// The displayed immutable report referenced by a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportRef {
    pub receipt_id: ReceiptId,
    pub report_hash: ReportHash,
    pub quote: Option<ReportQuote>,
}

/// Exact nonempty source text at a Unicode scalar range in the displayed report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportQuote {
    text: MessageBody,
    offset: u64,
}

impl ReportQuote {
    /// Bounds the addressed range without changing the supplied source bytes.
    pub fn new(text: MessageBody, offset: u64) -> Result<Self, Error> {
        let length = text.as_str().chars().count() as u64;
        if offset > MAX_SAFE_INTEGER - length {
            return Err(Error::InvalidRequest);
        }
        Ok(Self { text, offset })
    }

    pub fn text(&self) -> &MessageBody {
        &self.text
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn length(&self) -> u64 {
        self.text.as_str().chars().count() as u64
    }
}

/// The durable state used by the send and lookup operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryState {
    Queued,
    Dispatching,
    Started,
    Rejected,
    Uncertain,
}

/// Distinguishes safe dispatch from states requiring native reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoverableDeliveryState {
    Queued,
    Dispatching,
    Uncertain,
}

/// Exclusive position within one bounded pass over currently due intents.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DeliveryRecoveryCursor {
    pub due_at_ms: i64,
    pub delivery_id: DeliveryId,
}

/// One candidate discovered without loading its private message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoverableDelivery {
    pub cursor: DeliveryRecoveryCursor,
    pub state: RecoverableDeliveryState,
}

/// Exact immutable report identity pinned by one feedback admission.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryReport {
    pub receipt_id: ReceiptId,
    pub report_hash: ReportHash,
    pub current_receipt_id: Option<ReceiptId>,
}

/// The stored receipt. The internal delivery ID is never the client retry key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryReceipt {
    pub delivery_id: DeliveryId,
    pub submission_id: SubmissionId,
    pub target: SessionTarget,
    pub outcome: DeliveryOutcome,
    pub report_ref: Option<DeliveryReport>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// An exact native input address within the receipt's run/session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedInput {
    pub turn_id: TurnId,
    pub entry_id: InputId,
}

/// The recorded result. Started always includes the input that proves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryOutcome {
    Queued,
    Dispatching,
    Started(ObservedInput),
    Rejected,
    Uncertain,
}

/// Exact accepted delivery, attempt fence and native binding checked before dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryClaim {
    pub delivery_id: DeliveryId,
    pub fence: DeliveryFence,
    pub target: LeadTarget,
    pub purpose: MessagePurpose,
    pub work: DeliveryWork,
}

/// Only an exact queued claim carries input authorized for native dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryWork {
    Dispatch {
        text: MessageBody,
        report_ref: Option<ReportRef>,
        workflow: Option<Box<crate::workflow::WorkflowGuard>>,
        async_question: Option<Box<AsyncQuestionDispatch>>,
    },
    Reconcile {
        cursor: Option<String>,
        latest_only: bool,
    },
}

/// An outcome established by the host adapter for this exact claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryObservation {
    /// The host proved no native input occurred and the same delivery can retry.
    NotSubmitted,
    /// The native call succeeded. Exact input readback is still pending.
    Acknowledged,
    /// New capacity evidence was acquired before a recovery was sent.
    RecoveryAllowanceChanged(ReportHash),
    /// The input is observable, but starting an independent turn is unproved.
    UncertainInput {
        delivery_id: DeliveryId,
        input: ObservedInput,
    },
    /// A native input provably correlated with this delivery ID.
    Started {
        delivery_id: DeliveryId,
        input: ObservedInput,
    },
    /// The host rejected the input definitively.
    Rejected,
    /// A separately observed native answer made the unsent reply obsolete.
    QuestionAlreadyAnswered,
    /// The call might have taken effect, requiring reconciliation before retry.
    Uncertain,
    /// Exact readback can continue at an older native page. No dispatch is authorized.
    ReconcileFrom(String),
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
        binding: NativeBinding,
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
    ) -> BoxFuture<'_, Result<crate::workflow::WorkflowRequirements, Error>>;

    /// Commits a matching claim and fence. Started also requires its observed
    /// delivery ID to match the claim. A stale observation returns conflict.
    fn finish_delivery(
        &self,
        claim: DeliveryClaim,
        observation: DeliveryObservation,
    ) -> BoxFuture<'_, Result<DeliveryReceipt, Error>>;
}
