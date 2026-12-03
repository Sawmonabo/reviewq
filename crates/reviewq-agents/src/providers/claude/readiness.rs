//! Whether a Claude Code lead is ready for a message, from the turn its plugin reports.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::provider::ActiveCall;
use reviewq_core::providers::agents::services::Presence;
use reviewq_core::sessions::identity::LeadTarget;
use reviewq_core::sessions::readiness::{NativeWorkflowProof, Readiness, ReadinessHold};
use reviewq_protocol::ids::TurnId;

use super::Claude;
use super::transcript::workflow::claude_workflow_opening;

pub struct ClaudeWorkflow {
    claude: Arc<Claude>,
    state: Arc<dyn Presence>,
}

impl ClaudeWorkflow {
    pub fn new(claude: Arc<Claude>, state: Arc<dyn Presence>) -> Self {
        Self { claude, state }
    }
}

impl NativeWorkflowProof for ClaudeWorkflow {
    fn dispatch_readiness(&self, lead: LeadTarget) -> BoxFuture<'_, Result<Readiness, Error>> {
        Box::pin(async move {
            let context = self.state.claude_workflow_context(lead, None).await?;
            if let Some(ready) = context.ready {
                return Ok(Readiness::Ready(ready));
            }
            Ok(Readiness::Held(if context.active_turn.is_some() {
                ReadinessHold::ActiveWork
            } else {
                ReadinessHold::UnknownSettings
            }))
        })
    }

    fn ended_and_idle(&self, lead: LeadTarget, turn: TurnId) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            let current = self.state.claude_workflow_context(lead, Some(turn)).await?;
            Ok(current.idle && current.terminal.is_some())
        })
    }

    fn verify_active_call(
        &self,
        lead: LeadTarget,
        turn: Option<TurnId>,
        call_id: String,
    ) -> BoxFuture<'_, Result<ActiveCall, Error>> {
        Box::pin(async move {
            let context = self
                .state
                .claude_workflow_context(lead.clone(), None)
                .await?;
            let turn_id = context
                .active_turn
                .filter(|id| turn.as_ref().is_none_or(|turn| turn == id))
                .ok_or(Error::NotFound)?;
            let id = call_id.clone();
            let opening = self
                .claude
                .read_session(context.session, move |session, cancelled| {
                    claude_workflow_opening(&session, &id, cancelled)
                })
                .await?;
            if context.request.is_none() || context.request != opening.request {
                return Err(Error::Forbidden);
            }
            Ok(ActiveCall {
                lead,
                turn_id,
                call_id,
                source_generation: opening.generation,
                source_position: opening.position,
                request_entry_id: opening.request,
            })
        })
    }
}
