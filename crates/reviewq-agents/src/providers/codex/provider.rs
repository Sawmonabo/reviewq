//! Codex as core asks for an agent: each part is Codex itself, and each call goes to the file
//! that does the work.

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::provider::{
    AgentInterrupts, AgentLauncher, AgentProvider, AgentQuestions, AgentSessions, Attention,
    AttentionPoll, DirectSend, HookApproval, HookTrust, LostSessionRecovery, SessionProof,
    TrackedSession,
};
use reviewq_core::providers::agents::transcript::LiveTranscript;
use reviewq_core::sessions::identity::LeadTarget;
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use reviewq_core::sessions::readiness::ReadyWorkflow;
use reviewq_core::sessions::recovery::{Candidate, RecoveryAuthorization};
use reviewq_core::sessions::{
    DeliveryObservation, DispatchGuard, LiveHooks, MessageBody, NativeHost, ReportRef,
};
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, TurnId};

use super::Codex;
use super::caller::CodexSessions;
use super::descriptor::DESCRIPTOR;

impl AgentProvider for Codex {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn sessions(&self) -> &dyn AgentSessions {
        &CodexSessions
    }

    fn launcher(&self) -> Option<&dyn AgentLauncher> {
        Some(self)
    }

    fn questions(&self) -> &dyn AgentQuestions {
        self
    }

    fn interrupts(&self) -> Option<&dyn AgentInterrupts> {
        Some(self)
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
}

impl NativeHost for Codex {
    fn prove(&self, native_id: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(self.prove_lead(native_id))
    }

    fn interruptible_turn(
        &self,
        target: LeadTarget,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>> {
        Box::pin(async move { self.active_managed_turn(&target).await })
    }

    fn hooks_live(&self, thread: AgentSessionId) -> BoxFuture<'_, Result<LiveHooks, Error>> {
        Box::pin(async move { Ok(self.own_hooks_live(&thread).await) })
    }
}

impl AgentInterrupts for Codex {
    fn interrupt(&self, guard: InterruptGuard) -> BoxFuture<'_, Result<InterruptState, Error>> {
        let claim = guard.claim();
        Box::pin(self.stop_exact_turn(claim.target.clone(), claim.turn.clone()))
    }

    fn observe_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(self.observe_exact_interrupt(claim.target, claim.turn))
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
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(self.send_to_thread(target, delivery, body, report, guard))
    }

    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        cursor: Option<String>,
        require_new_turn: bool,
        latest_only: bool,
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(self.find_input(target, delivery, cursor, require_new_turn, latest_only))
    }
}

impl HookTrust for Codex {
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval, Error>> {
        Box::pin(self.approve_own_hooks())
    }
}

impl AttentionPoll for Codex {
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
