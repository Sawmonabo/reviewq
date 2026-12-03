//! What the delivery of a retry prompt does to the action it was sent for.

use std::sync::LazyLock;

use reviewq_protocol::api::actions::{ActionReason, ActionState};
use reviewq_protocol::ids::{ActionId, SubmissionId};
use reviewq_store::WriteTransaction;
use rusqlite::params;

use crate::Error;
use crate::rows::listed;
use crate::sessions::Settled;

/// A started or rejected retry: the action no longer waits on the submission. An action already
/// final keeps its state and reason and loses its due time; an open one is checked again in 10 s.
/// A retry rejected without proof gets here only once its watch ended with no record of it.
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
/// Applies the delivery of the retry prompt `submission` to `action`, and says whether the action
/// changed; the caller then advances the queue and announces it. Nothing changes when the action
/// no longer holds that submission.
pub(crate) fn apply_retry_delivery(
    tx: &WriteTransaction<'_>,
    action: &ActionId,
    submission: &SubmissionId,
    settled: Settled<'_>,
    at_ms: i64,
) -> Result<bool, Error> {
    let turn = match settled {
        Settled::Started(input) => Some(input.turn_id.as_str()),
        Settled::Refused | Settled::Unproved => None,
    };
    let changed = tx.prepare_cached(&SETTLED)?.execute(params![
        action.as_str(),
        submission.as_str(),
        turn,
        at_ms.saturating_add(10_000),
        at_ms
    ])?;
    Ok(changed != 0)
}
