//! An agent this installation does not have: it is registered like a present one and fills the
//! same parts, so the registry reads the same values for it, and each part refuses.

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::launch::{LaunchCheck, LaunchInput, LaunchOutcome, LaunchProgress, LaunchRead};
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::identity::AgentIdentity;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{
    AgentInterrupts, AgentLauncher, AgentProvider, AgentQuestions, AgentSessions, Attention,
    AttentionPoll, ChildCursor, DirectSend, HookApproval, HookTrust, LostSessionRecovery, Model,
    PolledSend, PromptRecord, RequestProof, SkillOption, TrackedSession, TranscriptAnchor,
};
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::providers::agents::transcript::{LiveTranscript, TranscriptFormat};
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use reviewq_core::sessions::readiness::ReadyWorkflow;
use reviewq_core::sessions::recovery::{Candidate, RecoveryAuthorization};
use reviewq_core::sessions::{
    Arrival, DeliveryObservation, DispatchGuard, Dispatched, MessageBody, QuestionAccess,
    QuestionAnswer, QuestionForm, QuestionReceipt, ReportRef, SettleRead,
};
use reviewq_core::transcripts::search::{LiveSearchPage, LiveSearchQuery};
use reviewq_core::transcripts::{
    Content, LiveContentRef, LiveSignal, LiveStamp, Navigation, NavigationQuery, Plan, Position,
    SourceAnchor, TranscriptSession, VisiblePage, document,
};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::{DeliveryId, InputId, SessionKey, TranscriptItemId, TurnId};
use reviewq_utils::fs::AbsolutePath;
use rusqlite::Connection;
use tokio::sync::broadcast;

/// An agent whose home folder or program this installation does not have. Each agent's folder
/// declares its own, beside the present agent's parts, naming the optional parts the present
/// one fills.
pub(crate) struct AbsentAgent {
    pub(crate) descriptor: &'static AgentDescriptor,
    /// The agent's own reader: it holds nothing and reads a tool call from the claim alone, so
    /// it answers whether or not the agent is set up here. It proves no session.
    pub(crate) sessions: &'static dyn AgentSessions,
    pub(crate) direct_send: bool,
    pub(crate) polled_send: bool,
    pub(crate) hook_trust: bool,
    pub(crate) attention: bool,
    pub(crate) recovery: bool,
    pub(crate) live_transcript: bool,
    /// The agent's check of its plugin's proof, which reads only the store, so it answers as
    /// with the agent.
    pub(crate) request_proof: Option<Box<dyn RequestProof>>,
    /// The format of the agent's own transcript files, which reads them without the agent.
    pub(crate) transcript: &'static dyn TranscriptFormat,
    /// The agent's routes: each answers as it does without the agent, `Unavailable` where it
    /// needs it.
    pub(crate) routes: Vec<Route>,
}

impl AgentProvider for AbsentAgent {
    fn descriptor(&self) -> &'static AgentDescriptor {
        self.descriptor
    }

    fn present(&self) -> bool {
        false
    }

    fn has_program(&self) -> bool {
        false
    }

    fn sessions(&self) -> &dyn AgentSessions {
        self.sessions
    }

    fn launcher(&self) -> &dyn AgentLauncher {
        &AbsentPart
    }

    fn questions(&self) -> &dyn AgentQuestions {
        &AbsentPart
    }

    fn interrupts(&self) -> &dyn AgentInterrupts {
        &AbsentPart
    }

    fn transcript(&self) -> &'static dyn TranscriptFormat {
        self.transcript
    }

    fn direct_send(&self) -> Option<&dyn DirectSend> {
        self.direct_send.then_some(&AbsentPart)
    }

    fn polled_send(&self) -> Option<&dyn PolledSend> {
        self.polled_send.then_some(&AbsentPart)
    }

    fn hook_trust(&self) -> Option<&dyn HookTrust> {
        self.hook_trust.then_some(&AbsentPart)
    }

    fn attention(&self) -> Option<&dyn AttentionPoll> {
        self.attention.then_some(&AbsentPart)
    }

    fn recovery(&self) -> Option<&dyn LostSessionRecovery> {
        self.recovery.then_some(&AbsentPart)
    }

    fn live_transcript(&self) -> Option<&dyn LiveTranscript> {
        self.live_transcript.then_some(&AbsentPart)
    }

    fn request_proof(&self) -> Option<&dyn RequestProof> {
        self.request_proof.as_deref()
    }

    fn routes(&self) -> Vec<Route> {
        self.routes.clone()
    }
}

/// Every part of an agent this installation does not have, and the launcher and interrupt of
/// one without its program. It sends nothing and starts nothing: the catalogue answers
/// `PreconditionFailed`, as no retry changes it; every other read answers `Unavailable`.
pub(crate) struct AbsentPart;

impl AgentLauncher for AbsentPart {
    fn models(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>, Error>> {
        Box::pin(async { Err(Error::PreconditionFailed) })
    }

    fn skills(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        Box::pin(async { Err(Error::PreconditionFailed) })
    }

    /// A caller asks `has_program` before it prepares a launch, so that this is not reached.
    /// If it is, the prompt is the arguments alone.
    fn skill_prompt(&self, _: &str, args: Option<&str>) -> String {
        args.unwrap_or_default().to_owned()
    }

    /// A caller asks `has_program` before it saves an attempt, so that this is not reached.
    /// If it is, `NotStarted` deletes the fresh attempt's row and nothing is sent.
    fn launch(&self, _: LaunchInput, _: LaunchProgress) -> BoxFuture<'_, LaunchOutcome> {
        Box::pin(async { LaunchOutcome::NotStarted })
    }

    /// An agent not set up here cannot be read; the settling task reads again later.
    fn settle_launch(&self, _: LaunchCheck) -> BoxFuture<'_, LaunchRead> {
        Box::pin(async { LaunchRead::Unread })
    }
}

impl AgentQuestions for AbsentPart {
    fn supports_questions(&self, _: &AgentIdentity) -> bool {
        false
    }

    fn questions(
        &self,
        _: QuestionAccess,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn answer_question(&self, _: QuestionAnswer) -> BoxFuture<'_, Result<QuestionForm, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// An agent not set up here shows no record of the answer.
    fn settle_answer(&self, _: QuestionAccess, _: QuestionReceipt) -> BoxFuture<'_, QuestionState> {
        Box::pin(async { QuestionState::Closed })
    }
}

impl AgentInterrupts for AbsentPart {
    fn interruptible_turn(
        &self,
        _: LeadTarget,
        _: Option<TurnId>,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn interrupt(&self, _: InterruptGuard) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// No agent is here to hold the turn, so its stop ends `rejected`.
    fn settle_interrupt(
        &self,
        _: InterruptClaim,
        _: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        Box::pin(async { Ok(Some(InterruptState::Rejected)) })
    }
}

impl DirectSend for AbsentPart {
    /// Nothing was sent, so the same delivery may be tried again.
    fn dispatch(
        &self,
        _: LeadTarget,
        _: DeliveryId,
        _: MessageBody,
        _: Option<ReportRef>,
        _: DispatchGuard,
    ) -> BoxFuture<'_, Dispatched> {
        Box::pin(async { Dispatched::Ended(DeliveryObservation::NotSubmitted) })
    }

    /// The session cannot be read, as when the agent cannot be reached, so the message waits
    /// for a later read.
    fn observe(
        &self,
        _: LeadTarget,
        _: DeliveryId,
        read: SettleRead,
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(async move { DeliveryObservation::Arrival(Arrival::Pending { turn: read.turn }) })
    }
}

impl PolledSend for AbsentPart {
    fn anchor(&self, _: TranscriptSession) -> BoxFuture<'_, Result<TranscriptAnchor, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn confirm_prompt(
        &self,
        _: TranscriptSession,
        _: TranscriptAnchor,
        _: InputId,
        _: MessageBody,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn find_prompt(
        &self,
        _: TranscriptSession,
        _: TranscriptAnchor,
        _: MessageBody,
    ) -> BoxFuture<'_, Result<PromptRecord, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }
}

impl HookTrust for AbsentPart {
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }
}

impl AttentionPoll for AbsentPart {
    /// Nothing, so the page of tracked sessions reads the same with the agent absent.
    fn last_poll(
        &self,
        _: &Connection,
        _: &SessionKey,
    ) -> Result<(Option<TurnId>, Option<ChildCursor>), Error> {
        Ok((None, None))
    }

    fn observe_attention(
        &self,
        _: TrackedSession,
    ) -> BoxFuture<'_, Result<Option<Attention>, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }
}

impl LostSessionRecovery for AbsentPart {
    fn prepare_recovery(
        &self,
        _: &Candidate,
    ) -> BoxFuture<'_, Result<(RecoveryAuthorization, ReadyWorkflow), Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }
}

impl LiveTranscript for AbsentPart {
    fn page(
        &self,
        _: TranscriptSession,
        _: Position,
        _: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn around(
        &self,
        _: TranscriptSession,
        _: TranscriptItemId,
        _: Option<(Position, String)>,
        _: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn content(
        &self,
        _: TranscriptSession,
        _: LiveContentRef,
        _: u64,
        _: u32,
    ) -> BoxFuture<'_, Result<Content, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn document(
        &self,
        _: TranscriptSession,
        _: LiveContentRef,
        _: document::Query,
    ) -> BoxFuture<'_, Result<document::Window, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn scan(
        &self,
        _: TranscriptSession,
        _: LiveContentRef,
        _: document::scan::ScanQuery,
    ) -> BoxFuture<'_, Result<reviewq_protocol::api::markdown::MarkdownScan, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn stamp(&self, _: TranscriptSession) -> BoxFuture<'_, Result<LiveStamp, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn search(
        &self,
        _: TranscriptSession,
        _: LiveSearchQuery,
    ) -> BoxFuture<'_, Result<LiveSearchPage, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn signals(
        &self,
        _: TranscriptSession,
        _: Option<(AbsolutePath, SourceAnchor)>,
        _: String,
    ) -> BoxFuture<'_, Result<Option<broadcast::Receiver<LiveSignal>>, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn plan(&self, _: TranscriptSession) -> BoxFuture<'_, Result<Plan, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn navigation(
        &self,
        _: TranscriptSession,
        _: NavigationQuery,
    ) -> BoxFuture<'_, Result<Navigation, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }
}
