//! The follow-up batch's moves. Every write to `followup_batches` is one function here: it asks
//! `next_batch_state` for the state, slot and hold it may write, and its `WHERE` names the state
//! it leaves. `monitor_allows` is the one text of "the monitor lets this batch work".

use std::sync::LazyLock;

use reviewq_protocol::api::followups::{BatchState, HoldReason, MonitorState, ResultKind};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::api::reports::DiscussionAssessment;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReviewId, RunId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::observations::transfer;
use super::{ExecutingCheck, PendingCheck, PreparedCheck};
use crate::Error;
use crate::reports::passes::open_for_batch;
use crate::rows::{parse, stored};
use crate::sessions::DeliveryOutcome;
use crate::sessions::identity::LeadTarget;
use crate::sessions::readiness::admit_automatic_message;
use crate::sessions::readiness::{MessageAdmission, ReadinessBinding};
use crate::settings;
use crate::sqlite::followups::work::idle::AWAITING_IDLE;
use crate::sqlite::followups::work::{
    CODEX_CONTEXT_READY, ELIGIBLE, FrozenManifest, FrozenMember, FrozenOriginal, baseline, emit,
    free_slots, members,
};

/// How long an automatic batch waits for more replies after its first one.
const DEBOUNCE_MS: i64 = 60_000;
/// The latest an automatic batch is due after its first reply, however many follow.
const MAX_DEBOUNCE_MS: i64 = 180_000;
/// How long a held pending batch waits before it is checked again.
const HOLD_RETRY_MS: i64 = 10_000;
/// The largest frozen manifest a reservation stores.
const MAX_MANIFEST_BYTES: usize = 128 * 1024;
/// `monitor_allows(true)`: a manual request on an enabled or paused monitor, or an enabled
/// automatic one.
static MONITOR_ALLOWS_MANUAL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "(b.manual_requested=1 AND m.state IN ('{enabled}','{paused}') OR {automatic})",
        enabled = MonitorState::Enabled.as_str(),
        paused = MonitorState::Paused.as_str(),
        automatic = automatic_rule(),
    )
});
/// `monitor_allows(false)`: an enabled automatic monitor.
static MONITOR_ALLOWS_AUTOMATIC: LazyLock<String> =
    LazyLock::new(|| format!("({})", automatic_rule()));

/// Whether a batch holds one of the review's follow-up slots: the `holds_slot` flag, which
/// splits `Executing` in two.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatchSlot {
    Held,
    Released,
}

impl BatchSlot {
    /// The stored flag.
    const fn flag(self) -> u8 {
        match self {
            Self::Held => 1,
            Self::Released => 0,
        }
    }
}

/// What happens to a batch, for `next_batch_state`.
#[derive(Clone, Copy)]
pub(crate) enum BatchEvent<'a> {
    Reserve,
    Delivered(&'a DeliveryOutcome),
    Completed,
    LeadIdle { closed: bool },
    Reconfigured,
    Archived,
    Hold(HoldReason),
    Resume,
}

/// Which pending batch `cancel_pending_batch` cancels, and what follows.
pub(crate) enum PendingCancel<'a> {
    /// The pending batch of generation `from`, whose members move to a pending batch of
    /// generation `to` of `run`.
    Reconfigured {
        from: Revision,
        to: Revision,
        run: &'a RunId,
        time: i64,
    },
    /// Every pending batch of the review, when its merge request closed.
    Archived,
}

/// The one table of allowed batch moves: the state, slot and hold a batch in `from` takes on
/// `event`, or `None` when the event does not move it.
pub(crate) fn next_batch_state(
    from: BatchState,
    event: BatchEvent<'_>,
) -> Option<(BatchState, BatchSlot, Option<HoldReason>)> {
    use BatchSlot::{Held, Released};
    use BatchState::{Cancelled, Completed, Executing, Pending, Reconciliation, Reserved};
    match (from, event) {
        (Pending, BatchEvent::Reserve) => Some((Reserved, Held, None)),
        (Pending, BatchEvent::Hold(reason)) => Some((Pending, Released, Some(reason))),
        (Pending, BatchEvent::Reconfigured) => {
            Some((Cancelled, Released, Some(HoldReason::MonitorReconfigured)))
        }
        (Pending, BatchEvent::Archived) => {
            Some((Cancelled, Released, Some(HoldReason::MergeRequestClosed)))
        }
        (Reserved, BatchEvent::Delivered(DeliveryOutcome::Started(_))) => {
            Some((Executing, Held, None))
        }
        (Reserved, BatchEvent::Delivered(DeliveryOutcome::Rejected)) => {
            Some((Reconciliation, Released, Some(HoldReason::DeliveryRejected)))
        }
        (Reserved, BatchEvent::Delivered(DeliveryOutcome::Uncertain)) => {
            Some((Reserved, Held, Some(HoldReason::DeliveryUncertain)))
        }
        (Executing, BatchEvent::Completed) => Some((Completed, Released, None)),
        (Executing, BatchEvent::LeadIdle { closed: true }) => {
            Some((Cancelled, Released, Some(HoldReason::MergeRequestClosed)))
        }
        (Executing, BatchEvent::LeadIdle { closed: false }) => {
            Some((Executing, Released, Some(HoldReason::FollowupInputRequired)))
        }
        (Executing, BatchEvent::Resume) => Some((Executing, Held, None)),
        _ => None,
    }
}

/// The SQL fragment "the monitor lets this batch work", over the monitor `m` and the batch `b`.
/// With `manual`, a manual request also counts. Each caller keeps its own flag terms.
pub(crate) fn monitor_allows(manual: bool) -> &'static str {
    if manual {
        &MONITOR_ALLOWS_MANUAL
    } else {
        &MONITOR_ALLOWS_AUTOMATIC
    }
}

/// The review's pending batch of `generation`, noted with this observation, or a new one for
/// the run's lead. A new automatic batch is due `DEBOUNCE_MS` after the observation; a manual
/// one at once. `NotFound` when the run's lead is gone or belongs to another review.
pub(crate) fn open_batch(
    db: &Connection,
    review: &ReviewId,
    run: &RunId,
    generation: Revision,
    time: i64,
    manual: bool,
) -> Result<String, Error> {
    let pending = BatchState::Pending.as_str();
    let ready = if manual {
        time
    } else {
        time.saturating_add(DEBOUNCE_MS)
    };
    let existing = db
        .query_row(
            &format!(
                "SELECT batch_id FROM followup_batches
                 WHERE review_id=?1 AND generation=?2 AND authority_verified=1 AND state='{pending}'"
            ),
            params![review.as_str(), generation.as_sqlite_integer()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        note_observation(db, &existing, time, ready, manual)?;
        return Ok(existing);
    }
    let lead = crate::sessions::lead_for_run(db, run)?.ok_or(Error::NotFound)?;
    if lead.review_id() != review {
        return Err(Error::NotFound);
    }
    let id = Uuid::new_v4().to_string();
    db.execute(
        &format!(
            "INSERT INTO followup_batches(batch_id,review_id,run_id,lead_session_key,generation,state,
                  authority_verified,holds_slot,due_at_ms,first_observed_at_ms,latest_observed_at_ms,manual_requested)
             VALUES(?1,?2,?3,?4,?5,'{pending}',1,{released},?6,?7,?7,?8)",
            released = BatchSlot::Released.flag(),
        ),
        params![id, review.as_str(), run.as_str(), lead.session_key().as_str(),
            generation.as_sqlite_integer(), ready, time, manual],
    )?;
    Ok(id)
}

/// Cancels a pending batch: on a new monitor generation its members move to a pending batch
/// of that generation; when the merge request closed, every pending batch of the review is
/// cancelled. No pending batch is no change.
pub(crate) fn cancel_pending_batch(
    db: &Connection,
    review: &ReviewId,
    cancel: PendingCancel<'_>,
) -> Result<(), Error> {
    let pending = BatchState::Pending;
    match cancel {
        PendingCancel::Reconfigured {
            from,
            to,
            run,
            time,
        } => {
            let (state, _, hold) =
                next_batch_state(pending, BatchEvent::Reconfigured).ok_or(Error::Internal)?;
            let old = db
                .query_row(
                    &format!(
                        "SELECT batch_id,manual_requested FROM followup_batches
                         WHERE review_id=?1 AND generation=?2 AND authority_verified=1
                           AND state='{pending}'"
                    ),
                    params![review.as_str(), from.as_sqlite_integer()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?;
            if let Some((old, manual)) = old {
                db.execute(
                    &format!(
                        "UPDATE followup_batches SET state='{state}',hold_reason=?2
                         WHERE batch_id=?1 AND state='{pending}'"
                    ),
                    params![old, hold.map(HoldReason::as_str)],
                )?;
                transfer(db, review, run, &old, to, time, manual)?;
            }
        }
        PendingCancel::Archived => {
            let (state, _, hold) =
                next_batch_state(pending, BatchEvent::Archived).ok_or(Error::Internal)?;
            db.execute(
                &format!(
                    "UPDATE followup_batches SET state='{state}',hold_reason=?2
                     WHERE review_id=?1 AND authority_verified=1 AND state='{pending}'"
                ),
                params![review.as_str(), hold.map(HoldReason::as_str)],
            )?;
        }
    }
    Ok(())
}

/// After a rejected delivery, moves the batch's members to a pending batch of the monitor's
/// current generation, when the monitor, the review and the project still allow it.
pub(crate) fn retry_batch(
    db: &Connection,
    review: &ReviewId,
    old: &str,
    time: i64,
) -> Result<(), Error> {
    let current = db
        .query_row(
            &format!(
                "SELECT m.run_id,m.generation,b.manual_requested FROM followup_batches b
                 JOIN followup_monitors m USING(review_id) JOIN reviews r USING(review_id)
                 WHERE b.review_id=?1 AND b.batch_id=?2 AND b.state='{reconciliation}' AND b.authority_verified=1
                   AND r.state='{open}' AND m.binding_verified=1 AND m.run_id=b.run_id AND m.reason IS NULL
                   AND {allows}
                   AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)",
                reconciliation = BatchState::Reconciliation.as_str(),
                open = MergeRequestState::Open.as_str(),
                allows = monitor_allows(true),
            ),
            params![review.as_str(), old],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((run, generation, manual)) = current {
        transfer(
            db,
            review,
            &parse(&run)?,
            old,
            stored(generation)?,
            time,
            manual,
        )?;
    }
    Ok(())
}

/// Holds a pending batch for `reason` and checks it again `HOLD_RETRY_MS` later. `StaleRevision`
/// when the batch is no longer pending at the check's generation. Answers whether the reason
/// changed, which the caller announces.
pub(crate) fn hold_batch(
    db: &Connection,
    check: &PendingCheck,
    reason: HoldReason,
) -> Result<bool, Error> {
    let pending = BatchState::Pending;
    let (_, _, hold) =
        next_batch_state(pending, BatchEvent::Hold(reason)).ok_or(Error::Internal)?;
    let current: Option<String> = db
        .query_row(
            &format!(
                "SELECT hold_reason FROM followup_batches WHERE batch_id=?1 AND review_id=?2
                 AND generation=?3 AND state='{pending}' AND authority_verified=1"
            ),
            params![
                check.batch_id,
                check.monitor.review.as_str(),
                check.monitor.generation.as_sqlite_integer()
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::StaleRevision)?;
    db.execute(
        &format!(
            "UPDATE followup_batches SET hold_reason=?2,due_at_ms=?3
             WHERE batch_id=?1 AND state='{pending}'"
        ),
        params![
            check.batch_id,
            hold.map(HoldReason::as_str),
            unix_millis()
                .ok_or(Error::Internal)?
                .saturating_add(HOLD_RETRY_MS)
        ],
    )?;
    Ok(current.as_deref() != Some(reason.as_str()))
}

/// Holds the executing batch `batch` for the user's input once its pass waits on the user or
/// its lead left the pass unfinished, so its slot can later be let go and a successor batch
/// take over its records. A batch already held, or not executing, is left as it is, silently.
pub(crate) fn hold_executing_batch(db: &Connection, batch: &str) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE followup_batches SET hold_reason=?2 WHERE batch_id=?1 AND state='executing'
           AND authority_verified=1 AND hold_reason IS NULL",
    )?
    .execute(params![batch, HoldReason::FollowupInputRequired.as_str()])?;
    Ok(())
}

/// Lets the executing batch `batch` of `review` wait for its lead again once its held pass
/// reopens: the hold for the user's input is cleared while the batch still keeps its slot. A
/// batch held for another reason, or no longer executing, is left as it is, silently.
pub(crate) fn resume_batch(db: &Connection, review: &str, batch: &str) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE followup_batches SET hold_reason=NULL WHERE review_id=?1 AND batch_id=?2
               AND state='executing' AND holds_slot=1 AND hold_reason=?3",
    )?
    .execute(params![
        review,
        batch,
        HoldReason::FollowupInputRequired.as_str()
    ])?;
    Ok(())
}

/// Reserves the checked pending batch for the lead: freezes its manifest, opens the successor
/// for the members the manifest leaves out, admits the prompt and announces the batch. The
/// batch, its eligibility, the settings, the lead, the report baseline and the members must
/// be the checked ones (else `StaleRevision`); a full set of slots is `Busy`.
pub(crate) fn reserve_batch(
    tx: &mut WriteTransaction<'_>,
    check: PreparedCheck,
) -> Result<(), Error> {
    let db = &**tx;
    let pending = &check.pending;
    let target = &pending.monitor;
    let when = unix_millis().ok_or(Error::Internal)?;
    let (state, slot, _) =
        next_batch_state(BatchState::Pending, BatchEvent::Reserve).ok_or(Error::Internal)?;
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM followup_batches b JOIN followup_monitors m USING(review_id)
         JOIN reviews r USING(review_id) WHERE b.batch_id=?1 AND b.review_id=?2 AND b.run_id=?3
           AND r.head_sha=?4 AND b.generation=?5 AND b.due_at_ms<=?6 AND {ELIGIBLE} AND {CODEX_CONTEXT_READY})"
    );
    let current: bool = db.query_row(
        &sql,
        params![
            pending.batch_id,
            target.review.as_str(),
            target.run.as_str(),
            check.checked_head.as_str(),
            target.generation.as_sqlite_integer(),
            when
        ],
        |row| row.get(0),
    )?;
    if !current
        || settings::revision(db)? != target.settings
        || crate::sessions::lead_for_run(db, &target.run)?.as_ref() != Some(&pending.lead)
    {
        return Err(Error::StaleRevision);
    }
    if free_slots(db)? == 0 {
        return Err(Error::Busy);
    }
    let (base, version) = baseline(db, &target.run)?;
    let selected = members(db, &target.review, &pending.batch_id)?;
    if base != pending.base || version != pending.disposition_version || selected != pending.members
    {
        return Err(Error::StaleRevision);
    }
    let submission: SubmissionId = parse(&Uuid::new_v4().to_string())?;
    let manifest = FrozenManifest {
        batch_id: pending.batch_id.clone(),
        submission_id: submission.to_string(),
        generation: target.generation.get(),
        source_sha: check.checked_head.to_string(),
        target_sha: None,
        report_receipt_id: base.as_ref().map(|base| base.receipt_id.to_string()),
        report_hash: base.as_ref().map(|base| base.sha256.to_string()),
        disposition_version: version.get(),
        model: check.ready.model.clone(),
        effort: check.ready.effort.clone(),
        observations: selected
            .into_iter()
            .map(|member| FrozenMember {
                id: member.observation_id,
                discussion_id: member.discussion_id,
                discussion_version: member.discussion_version,
                originals: member
                    .originals
                    .into_iter()
                    .map(|original| FrozenOriginal {
                        note_id: original.note_id,
                        reviewer_id: original.reviewer_id,
                    })
                    .collect(),
                finding_ids: member.finding_ids,
                prior_batches: member.prior_batches,
            })
            .collect(),
    };
    let manifest_json = serde_json::to_string(&manifest).map_err(|_| Error::Internal)?;
    if manifest_json.len() > MAX_MANIFEST_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    db.execute(
        &format!(
            "UPDATE followup_batches SET state='{state}',holds_slot={held},source_sha=?2,
                 base_receipt_id=?3,disposition_version=?4,private_manifest=?5,
                 submission_id=?6,hold_reason=NULL
             WHERE batch_id=?1 AND state='{pending}'",
            held = slot.flag(),
            pending = BatchState::Pending.as_str(),
        ),
        params![
            pending.batch_id,
            check.checked_head.as_str(),
            manifest.report_receipt_id,
            version.as_sqlite_integer(),
            manifest_json,
            manifest.submission_id
        ],
    )?;
    open_successor_batch(db, pending, &manifest, when)?;
    admit_automatic_message(
        tx,
        MessageAdmission {
            target: pending.lead.clone(),
            submission,
            body: check.prompt,
            binding: ReadinessBinding::Followup(pending.batch_id.clone()),
            settings: target.settings,
            head: check.checked_head,
            ready: check.ready,
        },
    )?;
    emit(tx, &target.review, &target.run)
}

/// Clears the manual request of the review's pending and reserved batches, when the user
/// pauses its monitor. Any count.
pub(crate) fn withdraw_manual_request(db: &Connection, review: &ReviewId) -> Result<(), Error> {
    db.execute(
        &format!(
            "UPDATE followup_batches SET manual_requested=0 WHERE review_id=?1 AND authority_verified=1
               AND state IN ('{pending}','{reserved}') AND manual_requested=1",
            pending = BatchState::Pending.as_str(),
            reserved = BatchState::Reserved.as_str(),
        ),
        [review.as_str()],
    )?;
    Ok(())
}

/// Applies a follow-up delivery's outcome to its reserved batch: started, it executes on the
/// agent's turn and its review pass opens; rejected, it waits for reconciliation and its
/// members are offered to a new pending batch; uncertain, it keeps its state with a hold.
/// Answers whether the batch changed; the caller then advances the queue and announces it.
pub(crate) fn apply_batch_delivery(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    batch: &str,
    submission: &SubmissionId,
    outcome: &DeliveryOutcome,
    timestamp: i64,
) -> Result<bool, Error> {
    let reserved = BatchState::Reserved.as_str();
    let Some((state, slot, hold)) =
        next_batch_state(BatchState::Reserved, BatchEvent::Delivered(outcome))
    else {
        return Ok(false);
    };
    let hold = hold.map(HoldReason::as_str);
    let changed = match outcome {
        DeliveryOutcome::Started(input) => tx.execute(
            &format!(
                "UPDATE followup_batches SET state='{state}',native_turn_id=?3,hold_reason=?4
                 WHERE batch_id=?1 AND state='{reserved}' AND submission_id=?2 AND authority_verified=1"
            ),
            params![batch, submission.as_str(), input.turn_id.as_str(), hold],
        )?,
        DeliveryOutcome::Rejected => tx.execute(
            &format!(
                "UPDATE followup_batches SET state='{state}',holds_slot={slot},hold_reason=?3
                 WHERE batch_id=?1 AND state='{reserved}' AND submission_id=?2 AND authority_verified=1",
                slot = slot.flag(),
            ),
            params![batch, submission.as_str(), hold],
        )?,
        DeliveryOutcome::Uncertain => tx.execute(
            &format!(
                "UPDATE followup_batches SET hold_reason=?3
                 WHERE batch_id=?1 AND submission_id=?2 AND state='{reserved}' AND authority_verified=1
                   AND hold_reason IS NOT ?3"
            ),
            params![batch, submission.as_str(), hold],
        )?,
        DeliveryOutcome::Queued | DeliveryOutcome::Dispatching => 0,
    };
    if changed != 0 {
        match outcome {
            DeliveryOutcome::Started(_) => {
                open_for_batch(tx, target.review_id(), batch, timestamp)?;
            }
            DeliveryOutcome::Rejected => retry_batch(tx, target.review_id(), batch, timestamp)?,
            _ => {}
        }
    }
    Ok(changed != 0)
}

/// Gives the lead's executing batch back its slot on the turn a recovery resumed, when the
/// batch ran on the failed turn and its monitor is still enabled and automatic. The caller has
/// proved, in the same write, that the recovery started that turn. A changed batch is
/// announced; no changed row is no change.
pub(crate) fn adopt_resumed_turn(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    resumed: &str,
    failed: &str,
) -> Result<(), Error> {
    let (state, slot, _) =
        next_batch_state(BatchState::Executing, BatchEvent::Resume).ok_or(Error::Internal)?;
    let adopted = tx.execute(
        &format!(
            "UPDATE followup_batches AS b SET continuation_turn_id=?4,holds_slot={held},hold_reason=NULL
             WHERE review_id=?1 AND run_id=?2 AND lead_session_key=?3 AND state='{state}'
               AND authority_verified=1 AND coalesce(continuation_turn_id,native_turn_id)=?5
               AND EXISTS(SELECT 1 FROM followup_monitors m WHERE m.review_id=b.review_id AND m.run_id=b.run_id
                 AND m.generation=b.generation AND m.binding_verified=1 AND {allows})",
            held = slot.flag(),
            allows = monitor_allows(false),
        ),
        params![
            lead.review_id().as_str(),
            lead.run_id().as_str(),
            lead.session_key().as_str(),
            resumed,
            failed
        ],
    )?;
    if adopted != 0 {
        crate::events::record(tx, &[ResourceKey::Followup(Some(lead.review_id().clone()))])?;
    }
    Ok(())
}

/// Records the batch's result and assessments and moves it from executing to completed.
/// `Conflict` when the batch is no longer executing; nothing is written then.
pub(crate) fn complete_batch(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    kind: ResultKind,
    assessments: &[DiscussionAssessment],
    manifest: &FrozenManifest,
    receipt: &str,
    time: i64,
) -> Result<(), Error> {
    let db = &**tx;
    let review = lead.review_id().as_str();
    let run = lead.run_id().as_str();
    let (state, slot, _) =
        next_batch_state(BatchState::Executing, BatchEvent::Completed).ok_or(Error::Internal)?;
    db.execute(
        "INSERT INTO followup_results(review_id,batch_id,run_id,receipt_id,kind,checked_sha,completed_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
         params![review,manifest.batch_id,run,receipt,kind.as_str(),manifest.source_sha,time],
    )?;
    for assessment in assessments {
        db.prepare_cached(
            "INSERT INTO followup_assessments(review_id,batch_id,discussion_id,conclusion,reason,next_action)
             VALUES(?1,?2,?3,?4,?5,?6)",
        )?.execute(params![review,manifest.batch_id,assessment.discussion_id.as_str(),assessment.conclusion.as_str(),
             assessment.reason,assessment.next_action.as_str()])?;
        for finding in &assessment.finding_ids {
            db.prepare_cached(
                "INSERT INTO followup_assessment_findings(review_id,batch_id,discussion_id,finding_id)
                 VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
            )?.execute(params![review,manifest.batch_id,assessment.discussion_id.as_str(),finding.to_string()])?;
        }
    }
    let changed = db.execute(
        &format!(
            "UPDATE followup_batches SET state='{state}',completed_at_ms=?2,holds_slot={released},
                 hold_reason=NULL
             WHERE batch_id=?1 AND authority_verified=1 AND state='{executing}'",
            released = slot.flag(),
            executing = BatchState::Executing.as_str(),
        ),
        params![manifest.batch_id, time],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    crate::events::record(tx, &[ResourceKey::Followup(Some(lead.review_id().clone()))])?;
    Ok(())
}

/// Lets go of the slot of an executing batch whose lead went idle: on a closed or merged merge
/// request the batch is cancelled; on an open one it keeps executing with its input hold.
/// `StaleRevision` when the run's lead changed. A changed batch is announced.
pub(crate) fn settle_idle_batch(
    tx: &mut WriteTransaction<'_>,
    check: ExecutingCheck,
) -> Result<(), Error> {
    let lead = &check.lead;
    if crate::sessions::lead_for_run(tx, lead.run_id())?.as_ref() != Some(lead) {
        return Err(Error::StaleRevision);
    }
    let key = params![
        check.batch_id,
        lead.run_id().as_str(),
        lead.session_key().as_str(),
        check.turn.as_str()
    ];
    let closed: Option<bool> = tx
        .query_row(
            &format!(
                "SELECT r.state IN ('{closed_state}','{merged}') FROM followup_batches b JOIN reviews r USING(review_id)
                 WHERE b.batch_id=?1 AND b.run_id=?2 AND b.lead_session_key=?3
                   AND coalesce(b.continuation_turn_id,b.native_turn_id)=?4 AND {AWAITING_IDLE}",
                closed_state = MergeRequestState::Closed.as_str(),
                merged = MergeRequestState::Merged.as_str(),
            ),
            key,
            |row| row.get(0),
        )
        .optional()?;
    let Some(closed) = closed else {
        return Ok(());
    };
    let executing = BatchState::Executing;
    let (state, slot, hold) =
        next_batch_state(executing, BatchEvent::LeadIdle { closed }).ok_or(Error::Internal)?;
    let completed = closed
        .then(|| unix_millis().ok_or(Error::Internal))
        .transpose()?;
    let updated = tx.execute(
        &format!(
            "UPDATE followup_batches SET state='{state}',holds_slot={released},hold_reason=?2,
                 completed_at_ms=coalesce(?3,completed_at_ms)
             WHERE batch_id=?1 AND state='{executing}'",
            released = slot.flag(),
        ),
        params![check.batch_id, hold.map(HoldReason::as_str), completed],
    )?;
    if updated != 0 {
        emit(tx, lead.review_id(), lead.run_id())?;
    }
    Ok(())
}

/// The automatic half of the monitor rule: an enabled monitor whose own setting, or else the
/// automatic preference, is on.
fn automatic_rule() -> String {
    format!(
        "m.state='{enabled}' AND coalesce(m.policy_override, (SELECT automatic FROM followup_preferences WHERE singleton=1), 0)=1",
        enabled = MonitorState::Enabled.as_str(),
    )
}

/// The pending batch that takes the members a reservation leaves out: the reserved batch's
/// review, run, lead, generation and manual request, due at the reservation, its observation
/// times the left members' earliest and latest. No member left out is no batch.
fn open_successor_batch(
    db: &Connection,
    pending: &PendingCheck,
    manifest: &FrozenManifest,
    time: i64,
) -> Result<(), Error> {
    let keep = serde_json::to_string(
        &manifest
            .observations
            .iter()
            .map(|member| member.id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|_| Error::Internal)?;
    let interval: Option<(i64, i64)> = db
        .query_row(
            "SELECT min(o.observed_at_ms),max(o.observed_at_ms) FROM followup_members m
         JOIN followup_observations o USING(review_id,observation_id)
         WHERE m.review_id=?1 AND m.batch_id=?2
           AND m.observation_id NOT IN (SELECT value FROM json_each(?3))
         HAVING count(*)>0",
            params![pending.monitor.review.as_str(), pending.batch_id, keep],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((first, last)) = interval else {
        return Ok(());
    };
    let new_id = Uuid::new_v4().to_string();
    db.execute(
        &format!(
            "INSERT INTO followup_batches(batch_id,review_id,run_id,lead_session_key,generation,state,
               authority_verified,holds_slot,manual_requested,due_at_ms,first_observed_at_ms,latest_observed_at_ms)
             SELECT ?2,review_id,run_id,lead_session_key,generation,'{pending}',1,{released},manual_requested,?3,?4,?5
             FROM followup_batches WHERE batch_id=?1",
            pending = BatchState::Pending.as_str(),
            released = BatchSlot::Released.flag(),
        ),
        params![pending.batch_id,new_id,time,first,last],
    )?;
    db.execute(
        "UPDATE followup_members SET batch_id=?4 WHERE review_id=?1 AND batch_id=?2
           AND observation_id NOT IN (SELECT value FROM json_each(?3))",
        params![
            pending.monitor.review.as_str(),
            pending.batch_id,
            keep,
            new_id
        ],
    )?;
    Ok(())
}

/// The pending batch's observation: its latest time, its due time (kept for a manual request,
/// else the sooner of `ready` and `MAX_DEBOUNCE_MS` after its first) and its manual request.
/// The caller has just read the pending row in the same write, so the count is not checked.
fn note_observation(
    db: &Connection,
    batch: &str,
    time: i64,
    ready: i64,
    manual: bool,
) -> Result<(), Error> {
    db.execute(
        &format!(
            "UPDATE followup_batches SET latest_observed_at_ms=max(latest_observed_at_ms,?2),
                due_at_ms=CASE WHEN manual_requested=1 THEN due_at_ms
                    ELSE min(?3,first_observed_at_ms+?5) END,
                manual_requested=max(manual_requested,?4)
             WHERE batch_id=?1 AND state='{pending}'",
            pending = BatchState::Pending.as_str(),
        ),
        params![batch, time, ready, manual, MAX_DEBOUNCE_MS],
    )?;
    Ok(())
}
