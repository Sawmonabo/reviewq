//! Selects the proof reader by the registered native binding.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::hosts::identity::{HostProvider, LeadTarget};
use reviewq_core::workflow::{NativeCall, NativeWorkflowProof, WorkflowHold, WorkflowReadiness};
use reviewq_protocol::ids::TurnId;

use crate::Codex;

pub struct Workflows {
    codex: Option<Arc<Codex>>,
    claude: Option<Arc<dyn NativeWorkflowProof>>,
}

impl Workflows {
    pub fn new(codex: Option<Arc<Codex>>) -> Self {
        Self {
            codex,
            claude: None,
        }
    }

    pub fn with_claude(mut self, claude: Option<Arc<dyn NativeWorkflowProof>>) -> Self {
        self.claude = claude;
        self
    }

    fn reader(&self, lead: &LeadTarget) -> Result<&dyn NativeWorkflowProof, Error> {
        match lead.binding().identity().provider() {
            HostProvider::Codex => self
                .codex
                .as_deref()
                .map(|codex| codex as &dyn NativeWorkflowProof),
            HostProvider::Claude => self.claude.as_deref(),
        }
        .ok_or(Error::Unavailable)
    }

    fn readiness(
        &self,
        lead: LeadTarget,
        followup: bool,
    ) -> BoxFuture<'_, Result<WorkflowReadiness, Error>> {
        Box::pin(async move {
            match self.reader(&lead) {
                Ok(reader) if followup => reader.followup_readiness(lead).await,
                Ok(reader) => reader.dispatch_readiness(lead).await,
                Err(_) if lead.binding().identity().provider() == HostProvider::Claude => {
                    Ok(WorkflowReadiness::Held(WorkflowHold::MissingCompanion))
                }
                Err(_) => Ok(WorkflowReadiness::Held(WorkflowHold::ProviderUnavailable)),
            }
        })
    }
}

impl NativeWorkflowProof for Workflows {
    fn prepare_recovery(
        &self,
        candidate: &reviewq_core::hosts::recovery::Candidate,
    ) -> BoxFuture<
        '_,
        Result<
            (
                reviewq_core::hosts::recovery::RecoveryAuthorization,
                reviewq_core::workflow::ReadyWorkflow,
            ),
            Error,
        >,
    > {
        let lead = candidate.lead.clone();
        let id = candidate.episode.id.clone();
        let turn = candidate.episode.turn.clone();
        let kind = candidate.episode.kind;
        let account = candidate.account.clone();
        let provider = candidate.model_provider.clone();
        Box::pin(async move {
            self.codex
                .as_ref()
                .ok_or(Error::Unavailable)?
                .prepare_continuation(&lead, id, turn, kind, (account, provider), false)
                .await
        })
    }

    fn observe_attention(
        &self,
        target: reviewq_core::notifications::TrackedNative,
    ) -> BoxFuture<'_, Result<Option<reviewq_core::notifications::NativeAttention>, Error>> {
        Box::pin(async move {
            match target.session.binding.identity().provider() {
                HostProvider::Codex => {
                    self.codex
                        .as_ref()
                        .ok_or(Error::Unavailable)?
                        .attention(target)
                        .await
                }
                HostProvider::Claude => Ok(None),
            }
        })
    }

    fn dispatch_readiness(
        &self,
        lead: LeadTarget,
    ) -> BoxFuture<'_, Result<WorkflowReadiness, Error>> {
        self.readiness(lead, false)
    }

    fn followup_readiness(
        &self,
        lead: LeadTarget,
    ) -> BoxFuture<'_, Result<WorkflowReadiness, Error>> {
        self.readiness(lead, true)
    }

    fn ended_and_idle(&self, lead: LeadTarget, turn: TurnId) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move { self.reader(&lead)?.ended_and_idle(lead, turn).await })
    }

    fn verify_active_call(
        &self,
        lead: LeadTarget,
        turn: Option<TurnId>,
        call_id: String,
    ) -> BoxFuture<'_, Result<NativeCall, Error>> {
        Box::pin(async move {
            self.reader(&lead)?
                .verify_active_call(lead, turn, call_id)
                .await
        })
    }
}
