//! Whether a Claude Code lead is ready for a message, from the turn its plugin reports.

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::ActiveCall;
use reviewq_core::providers::agents::services::AgentStore;
use reviewq_core::sessions::readiness::{Readiness, ReadinessHold};
use reviewq_protocol::ids::TurnId;

use super::Claude;
use super::plugin_sessions::{ClaudeWorkflowContext, workflow_context};
use super::transcript::workflow::claude_workflow_opening;

/// Ready with the settings of the lead's last turn; else held while a turn runs, or because
/// the settings are not known. A follow-up asks the same.
pub(super) async fn readiness(store: &AgentStore, lead: &LeadTarget) -> Result<Readiness, Error> {
    let context = context(store, lead, None).await?;
    if let Some(ready) = context.ready {
        return Ok(Readiness::Ready(ready));
    }
    Ok(Readiness::Held(if context.active_turn.is_some() {
        ReadinessHold::ActiveWork
    } else {
        ReadinessHold::UnknownSettings
    }))
}

/// Whether `turn` ended, as the plugin reported, with the lead idle.
pub(super) async fn ended_and_idle(
    store: &AgentStore,
    lead: &LeadTarget,
    turn: &TurnId,
) -> Result<bool, Error> {
    let current = context(store, lead, Some(turn.clone())).await?;
    Ok(current.idle && current.terminal.is_some())
}

/// The tool call `call_id` that opened in the lead's running turn, in `turn` when one is
/// named, answering the request the plugin reported.
pub(super) async fn active_call(
    claude: &Claude,
    store: &AgentStore,
    lead: &LeadTarget,
    turn: Option<&TurnId>,
    call_id: &str,
) -> Result<ActiveCall, Error> {
    let context = context(store, lead, None).await?;
    let turn_id = context
        .active_turn
        .filter(|id| turn.is_none_or(|turn| turn == id))
        .ok_or(Error::NotFound)?;
    let id = call_id.to_owned();
    let opening = claude
        .read_session(context.session, move |session, cancelled| {
            claude_workflow_opening(&session, &id, cancelled)
        })
        .await?;
    if context.request.is_none() || context.request != opening.request {
        return Err(Error::Forbidden);
    }
    Ok(ActiveCall {
        lead: lead.clone(),
        turn_id,
        call_id: call_id.to_owned(),
        source_generation: opening.generation,
        source_position: opening.position,
        request_entry_id: opening.request,
    })
}

/// What the lead's readiness reads, in one read of the store.
async fn context(
    store: &AgentStore,
    lead: &LeadTarget,
    turn: Option<TurnId>,
) -> Result<ClaudeWorkflowContext, Error> {
    let lead = lead.clone();
    store.read(move |db| workflow_context(db, lead, turn)).await
}
