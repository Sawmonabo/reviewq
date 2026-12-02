//! The follow-up monitor's moves: every write of a monitor's state, reason or last complete
//! observation. Three accept a monitor in any state, as the commands and the poll rely on:
//! `enrol_monitor` (an upsert), `resume_monitor` and `pause_on_approval`; `accepts` says which
//! user commands an archived monitor refuses.

use reviewq_protocol::api::followups::{MonitorReason, MonitorState};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReviewId, RunId};
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, params};

use super::batches::{PendingCancel, cancel_pending_batch};
use super::commands::MonitorCommand;
use super::polling::{ACTIVE, MonitoredReview};
use crate::Error;
use crate::providers::git_hosting::provider::WorkflowSnapshot;
use crate::queue;
use crate::settings;

/// The first monitor of a review, enabled at generation 1 by the poll, for the account signed
/// in to `observation`, with its time as the last complete observation.
pub(crate) fn start_monitor(
    db: &Connection,
    review: &ReviewId,
    run: &RunId,
    now: i64,
    observation: &WorkflowSnapshot,
) -> Result<(), Error> {
    db.execute(
        &format!(
            "INSERT INTO followup_monitors(review_id,run_id,generation,state,reviewer_id,binding_verified,updated_at_ms,last_complete_observation_ms)
             VALUES(?1,?2,1,'{enabled}',?3,1,?4,?5)",
            enabled = MonitorState::Enabled.as_str(),
        ),
        params![
            review.as_str(),
            run.as_str(),
            observation.authenticated_actor.to_string(),
            now,
            observation.observed_at_ms
        ],
    )?;
    Ok(())
}

/// The user's monitor of the review as `generation`, in `state`, with its own setting on when
/// enabled, its reason cleared and its flag set, for the account signed in to `observation`;
/// any earlier monitor of the review is replaced.
pub(crate) fn enrol_monitor(
    db: &Connection,
    review: &ReviewId,
    run: &RunId,
    generation: Revision,
    state: MonitorState,
    time: i64,
    observation: &WorkflowSnapshot,
) -> Result<(), Error> {
    db.execute(
        "INSERT INTO followup_monitors(review_id, run_id, generation, state, policy_override,
             binding_verified, updated_at_ms, reviewer_id, last_complete_observation_ms) VALUES(?1,?2,?3,?4,?5,1,?6,?7,?8)
         ON CONFLICT(review_id) DO UPDATE SET run_id=excluded.run_id, generation=excluded.generation,
             state=excluded.state, policy_override=excluded.policy_override,
             binding_verified=1, reason=NULL, updated_at_ms=excluded.updated_at_ms,
             reviewer_id=excluded.reviewer_id,last_complete_observation_ms=excluded.last_complete_observation_ms",
        params![review.as_str(), run.as_str(), generation.as_sqlite_integer(),
            state.as_str(), state == MonitorState::Enabled, time,
            observation.authenticated_actor.to_string(), observation.observed_at_ms],
    )?;
    Ok(())
}

/// Pauses the user's monitor: its own setting off and its reason cleared. The caller has
/// refused an archived monitor.
pub(crate) fn pause_monitor(db: &Connection, review: &ReviewId, time: i64) -> Result<(), Error> {
    db.execute(
        &format!(
            "UPDATE followup_monitors SET state='{paused}', policy_override=0, reason=NULL,
                 updated_at_ms=max(updated_at_ms,?2) WHERE review_id=?1 AND state<>'{archived}'",
            paused = MonitorState::Paused.as_str(),
            archived = MonitorState::Archived.as_str(),
        ),
        params![review.as_str(), time],
    )?;
    Ok(())
}

/// Enables the user's monitor, in any state: its own setting on and its reason cleared.
pub(crate) fn resume_monitor(db: &Connection, review: &ReviewId, time: i64) -> Result<(), Error> {
    db.execute(
        &format!(
            "UPDATE followup_monitors SET state='{enabled}', policy_override=1, reason=NULL,
                 updated_at_ms=max(updated_at_ms,?2) WHERE review_id=?1",
            enabled = MonitorState::Enabled.as_str(),
        ),
        params![review.as_str(), time],
    )?;
    Ok(())
}

/// Archives the review's monitor when its merge request closed, and cancels its pending
/// batches. Answers whether a monitor changed.
pub(crate) fn archive_monitor(db: &Connection, review: &ReviewId, now: i64) -> Result<bool, Error> {
    let archived = MonitorState::Archived.as_str();
    let changed = db.execute(
        &format!(
            "UPDATE followup_monitors SET state='{archived}',reason=?2,updated_at_ms=max(updated_at_ms,?3)
             WHERE review_id=?1 AND state<>'{archived}'"
        ),
        params![
            review.as_str(),
            MonitorReason::MergeRequestClosed.as_str(),
            now
        ],
    )?;
    cancel_pending_batch(db, review, PendingCancel::Archived)?;
    Ok(changed != 0)
}

/// Pauses the review's monitor, in any state, once the reviewer approved the merge request.
pub(crate) fn pause_on_approval(db: &Connection, review: &ReviewId, now: i64) -> Result<(), Error> {
    db.execute(
        &format!(
            "UPDATE followup_monitors SET state='{paused}',reason=?2,updated_at_ms=max(updated_at_ms,?3)
             WHERE review_id=?1",
            paused = MonitorState::Paused.as_str(),
        ),
        params![
            review.as_str(),
            MonitorReason::ApprovalConfirmed.as_str(),
            now
        ],
    )?;
    Ok(())
}

/// Records why the review's monitor stopped watching, and announces it when the reason
/// changed. The same reason again is no change.
pub(crate) fn set_monitor_reason(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    now: i64,
    reason: MonitorReason,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE followup_monitors SET reason=?2,updated_at_ms=max(updated_at_ms,?3)
         WHERE review_id=?1 AND reason IS NOT ?2",
        params![review.as_str(), reason.as_str(), now],
    )?;
    if changed != 0 {
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Followup(Some(review.clone())),
                ResourceKey::Review(Some(review.clone())),
                ResourceKey::Queue,
            ],
        )?;
    }
    Ok(())
}

/// Clears the reason the review's monitor stopped watching. Answers whether it had one.
pub(crate) fn clear_monitor_reason(
    db: &Connection,
    review: &ReviewId,
    now: i64,
) -> Result<bool, Error> {
    let changed = db.execute(
        "UPDATE followup_monitors SET reason=NULL,updated_at_ms=max(updated_at_ms,?2)
         WHERE review_id=?1 AND reason IS NOT NULL",
        params![review.as_str(), now],
    )?;
    Ok(changed != 0)
}

/// Records the time of the review's last complete observation.
pub(crate) fn record_complete_observation(
    db: &Connection,
    review: &ReviewId,
    observed_at_ms: i64,
) -> Result<(), Error> {
    db.execute(
        "UPDATE followup_monitors SET last_complete_observation_ms=?2 WHERE review_id=?1",
        params![review.as_str(), observed_at_ms],
    )?;
    Ok(())
}

/// Whether a monitor in `state` takes the user's `command`: pause and review now refuse an
/// archived monitor; configure and resume take any state.
pub(crate) fn accepts(state: MonitorState, command: &MonitorCommand) -> bool {
    match command {
        MonitorCommand::Pause | MonitorCommand::ReviewNow => state != MonitorState::Archived,
        MonitorCommand::Configure { .. } | MonitorCommand::Resume => true,
    }
}

/// `StaleRevision` unless the target's monitor is still the active automatic one of its run
/// and generation, under the same settings.
pub(crate) fn active(db: &Connection, target: &MonitoredReview) -> Result<(), Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM followup_monitors m JOIN reviews r USING(review_id)
           WHERE m.review_id=?1 AND m.run_id=?2 AND m.generation=?3 AND {active})",
        active = ACTIVE.as_str(),
    );
    let unchanged: bool = db.query_row(
        &sql,
        params![
            target.review.as_str(),
            target.run.as_str(),
            target.generation.as_sqlite_integer()
        ],
        |row| row.get(0),
    )?;
    if !unchanged || target.settings != settings::revision(db)? {
        return Err(Error::StaleRevision);
    }
    Ok(())
}
