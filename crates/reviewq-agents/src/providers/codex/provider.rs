//! Codex as core asks for an agent: each part is Codex itself, and each call goes to the file
//! that does the work.

use std::sync::Weak;

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{
    ActiveCall, AgentInterrupts, AgentLauncher, AgentProvider, AgentQuestions, AgentSessions,
    Attention, AttentionPoll, CallerClaim, CallerLookup, ChildCursor, DirectSend, HookApproval,
    HookTrust, LostSessionRecovery, SessionProof, TrackedSession,
};
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::providers::agents::services::AgentStore;
use reviewq_core::providers::agents::transcript::{LiveTranscript, TranscriptFormat};
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use reviewq_core::sessions::readiness::{Readiness, ReadinessCheck, ReadyWorkflow};
use reviewq_core::sessions::recovery::{Candidate, RecoveryAuthorization};
use reviewq_core::sessions::{
    DeliveryObservation, DispatchGuard, Dispatched, MessageBody, ReportRef, SettleRead,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::{Error, WeakCore};
use reviewq_protocol::api::sessions::TerminalHandoff;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, SessionKey, TurnId};
use rusqlite::Connection;

use super::Codex;
use super::caller::CodexSessions;
use super::descriptor::DESCRIPTOR;
use super::routes::routes;
use super::transcript::CODEX;
use crate::providers::absent::AbsentAgent;

/// Codex when this installation lacks its program or its home folder. It fills the parts
/// Codex fills below, so the registry still reads it as sent to directly and resuming a lost
/// session. `absent` gives it Codex's routes.
pub(crate) const ABSENT: AbsentAgent = AbsentAgent {
    descriptor: &DESCRIPTOR,
    sessions: &CodexSessions,
    direct_send: true,
    polled_send: false,
    hook_trust: true,
    attention: true,
    recovery: true,
    live_transcript: true,
    request_proof: None,
    transcript: &CODEX,
    routes: Vec::new(),
};

/// Codex is built only with its program and its home folder, so it has both.
impl AgentProvider for Codex {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn present(&self) -> bool {
        true
    }

    fn has_program(&self) -> bool {
        true
    }

    fn sessions(&self) -> &dyn AgentSessions {
        self
    }

    fn launcher(&self) -> &dyn AgentLauncher {
        self
    }

    fn questions(&self) -> &dyn AgentQuestions {
        self
    }

    fn interrupts(&self) -> &dyn AgentInterrupts {
        self
    }

    fn transcript(&self) -> &'static dyn TranscriptFormat {
        &CODEX
    }

    fn direct_send(&self) -> Option<&dyn DirectSend> {
        Some(self)
    }

    fn hook_trust(&self) -> Option<&dyn HookTrust> {
        Some(self)
    }

    fn attention(&self) -> Option<&dyn AttentionPoll> {
        Some(self)
    }

    fn recovery(&self) -> Option<&dyn LostSessionRecovery> {
        Some(self)
    }

    fn live_transcript(&self) -> Option<&dyn LiveTranscript> {
        Some(self)
    }

    fn routes(&self) -> Vec<Route> {
        self.routes.clone()
    }
}

/// A tool call is read as `CodexSessions` reads it; the rest asks the Codex daemon.
impl AgentSessions for Codex {
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup, Error> {
        CodexSessions.read_caller(claim)
    }

    fn prove(&self, thread: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(self.prove_lead(thread))
    }

    fn readiness<'a>(
        &'a self,
        lead: &'a LeadTarget,
        check: ReadinessCheck,
    ) -> BoxFuture<'a, Result<Readiness, Error>> {
        Box::pin(self.lead_readiness(lead, check))
    }

    fn ended_and_idle<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: &'a TurnId,
    ) -> BoxFuture<'a, Result<bool, Error>> {
        Box::pin(self.turn_ended_and_idle(lead, turn))
    }

    fn verify_active_call<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: Option<&'a TurnId>,
        call: &'a str,
    ) -> BoxFuture<'a, Result<ActiveCall, Error>> {
        Box::pin(self.active_action_call(lead, turn, call))
    }

    /// `codex resume <thread>`, with the home folder set.
    fn terminal<'a>(
        &'a self,
        session: &'a TranscriptSession,
        open: bool,
    ) -> BoxFuture<'a, Result<TerminalHandoff, Error>> {
        Box::pin(async move {
            let program = match self.terminal.resolve(session).await? {
                Ok(program) => program,
                Err(refusal) => return Ok(refusal),
            };
            let thread = session.binding.identity().agent_session_id().as_str();
            program
                .hand_off(DESCRIPTOR.home.variable, "resume", thread, open)
                .await
        })
    }
}

/// Codex shows its running turn itself, so `running` is not read.
impl AgentInterrupts for Codex {
    fn interruptible_turn(
        &self,
        lead: LeadTarget,
        _: Option<TurnId>,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>> {
        Box::pin(async move { self.active_managed_turn(&lead).await })
    }

    fn interrupt(
        &self,
        guard: InterruptGuard,
    ) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        let claim = guard.claim();
        Box::pin(self.stop_exact_turn(claim.target.clone(), claim.turn.clone()))
    }

    fn settle_interrupt(
        &self,
        claim: InterruptClaim,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<InterruptState>, Error>> {
        Box::pin(self.settle_stop(claim.target, claim.turn, session))
    }
}

impl DirectSend for Codex {
    fn dispatch(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        body: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> BoxFuture<'_, Dispatched> {
        Box::pin(self.send_to_thread(target, delivery, body, report, guard))
    }

    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        read: SettleRead,
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(self.settle(target, delivery, read))
    }
}

impl HookTrust for Codex {
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval, Error>> {
        Box::pin(self.approve_own_hooks())
    }
}

impl AttentionPoll for Codex {
    fn last_poll(
        &self,
        db: &Connection,
        session: &SessionKey,
    ) -> Result<(Option<TurnId>, Option<ChildCursor>), Error> {
        super::polls::last_poll(db, session)
    }

    fn observe_attention(
        &self,
        target: TrackedSession,
    ) -> BoxFuture<'_, Result<Option<Attention>, Error>> {
        Box::pin(self.attention(target))
    }
}

impl LostSessionRecovery for Codex {
    fn prepare_recovery(
        &self,
        candidate: &Candidate,
    ) -> BoxFuture<'_, Result<(RecoveryAuthorization, ReadyWorkflow), Error>> {
        let lead = candidate.lead.clone();
        let id = candidate.episode.id.clone();
        let turn = candidate.episode.turn.clone();
        let kind = candidate.episode.kind;
        let account = candidate.account.clone();
        let provider = candidate.model_provider.clone();
        Box::pin(async move {
            self.prepare_continuation(&lead, id, turn, kind, (account, provider), false)
                .await
        })
    }
}

/// Codex when this installation lacks its program or its home folder, serving Codex's routes
/// over `core` and `store`.
pub(crate) fn absent(core: WeakCore, store: AgentStore) -> AbsentAgent {
    AbsentAgent {
        routes: routes(core, store, Weak::new()),
        ..ABSENT
    }
}
