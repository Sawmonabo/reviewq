//! What the delivery of a retry prompt does to the action it was sent for.

use std::sync::LazyLock;

use reviewq_protocol::api::actions::{ActionReason, ActionState};
use reviewq_protocol::ids::{ActionId, SubmissionId};
use reviewq_store::WriteTransaction;
use rusqlite::params;

use crate::Error;
use crate::sessions::DeliveryOutcome;

/// A started or rejected retry: the action no longer waits on the submission. An action already
/// final keeps its state and reason and loses its due time; an open one is checked again in 10 s.
static SETTLED: LazyLock<String> = LazyLock::new(|| {
    let last = listed(ActionState::FINAL);
    format!(
        "UPDATE actions SET pending_submission_id=NULL,
           state=CASE WHEN state IN ({last}) THEN state WHEN ?3 IS NULL THEN '{needs_input}' ELSE '{checking}' END,
           last_executed_submission_id=CASE WHEN ?3 IS NULL THEN last_executed_submission_id ELSE ?2 END,
           last_executed_turn_id=coalesce(?3,last_executed_turn_id),
           due_at_ms=CASE WHEN state IN ({last}) THEN NULL ELSE ?4 END,
           reason=CASE WHEN state IN ({last}) THEN reason WHEN ?3 IS NULL THEN '{rejected}' ELSE NULL END,
           revision=revision+1,updated_at_ms=max(updated_at_ms,?5)
         WHERE action_id=?1 AND pending_submission_id=?2",
        needs_input = ActionState::NeedsInput.as_str(),
        checking = ActionState::Checking.as_str(),
        rejected = ActionReason::PublicationDeliveryRejected.as_str(),
    )
});
/// A retry whose delivery is uncertain: an open action asks the reviewer, checked again in 60 s.
static UNCERTAIN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE actions SET state='{needs_input}',reason='{uncertain}',due_at_ms=?3,
            revision=revision+1,updated_at_ms=max(updated_at_ms,?4)
         WHERE action_id=?1 AND pending_submission_id=?2
           AND state IN ({open}) AND reason IS NOT '{uncertain}'",
        needs_input = ActionState::NeedsInput.as_str(),
        open = listed(ActionState::OPEN),
        uncertain = ActionReason::PublicationDeliveryUncertain.as_str(),
    )
});

/// Applies the delivery of the retry prompt `submission` to `action`, and says whether the action
/// changed; the caller then advances the queue and announces it. Nothing changes when the action
/// no longer holds that submission, or an uncertain delivery was already recorded.
pub(crate) fn apply_retry_delivery(
    tx: &WriteTransaction<'_>,
    action: &ActionId,
    submission: &SubmissionId,
    outcome: &DeliveryOutcome,
    at_ms: i64,
) -> Result<bool, Error> {
    let changed = match outcome {
        DeliveryOutcome::Started(input) => tx.prepare_cached(&SETTLED)?.execute(params![
            action.as_str(),
            submission.as_str(),
            input.turn_id.as_str(),
            at_ms.saturating_add(10_000),
            at_ms
        ])?,
        DeliveryOutcome::Rejected => tx.prepare_cached(&SETTLED)?.execute(params![
            action.as_str(),
            submission.as_str(),
            None::<&str>,
            at_ms.saturating_add(10_000),
            at_ms
        ])?,
        DeliveryOutcome::Uncertain => tx.prepare_cached(&UNCERTAIN)?.execute(params![
            action.as_str(),
            submission.as_str(),
            at_ms.saturating_add(60_000),
            at_ms
        ])?,
        DeliveryOutcome::Queued | DeliveryOutcome::Dispatching => 0,
    };
    Ok(changed != 0)
}

/// The states as an SQL list of their texts.
fn listed(states: &[ActionState]) -> String {
    states
        .iter()
        .map(|state| format!("'{}'", state.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}
