use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::hosts::identity::LeadTarget;
use reviewq_core::providers::agents::provider::ActiveCall;
use reviewq_core::providers::agents::services::Presence;
use reviewq_core::workflow::{NativeWorkflowProof, WorkflowHold, WorkflowReadiness};
use reviewq_protocol::ids::TurnId;

use super::Claude;
use crate::history::claude_workflow_opening;

pub struct ClaudeWorkflow {
    native: Arc<Claude>,
    state: Arc<dyn Presence>,
}

impl ClaudeWorkflow {
    pub fn new(native: Arc<Claude>, state: Arc<dyn Presence>) -> Self {
        Self { native, state }
    }
}

impl NativeWorkflowProof for ClaudeWorkflow {
    fn dispatch_readiness(
        &self,
        lead: LeadTarget,
    ) -> BoxFuture<'_, Result<WorkflowReadiness, Error>> {
        Box::pin(async move {
            let context = self.state.claude_workflow_context(lead, None).await?;
            if let Some(ready) = context.ready {
                return Ok(WorkflowReadiness::Ready(ready));
            }
            Ok(WorkflowReadiness::Held(if context.active_turn.is_some() {
                WorkflowHold::ActiveWork
            } else {
                WorkflowHold::UnknownSettings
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
                .native
                .read_native(context.session, move |session, cancelled| {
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
