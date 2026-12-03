//! The due check of a declared action: reading the merge request again, deciding the action's
//! next state with `next_action_state`, and the retry prompt sent to the lead when a target or
//! the approval is still missing.

use reviewq_protocol::api::actions::{ActionReason, ActionState, Approval, Evidence};
use reviewq_protocol::api::notifications::{NotificationKind, NotificationSource};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::SubmissionId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use uuid::Uuid;

use super::declaration::at_open_head;
use super::evidence::publication_observation;
use super::{Action, ActionWork, Actions, PublicationEvidence, TargetObservation, by_id, current};
use crate::events::{Snapshot, snapshot};
use crate::notifications::{Observation, record_notification};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::queue;
use crate::rows::{parse, text};
use crate::sessions::MessageBody;
use crate::sessions::presence::presence_unknown;
use crate::sessions::readiness::admit_automatic_message;
use crate::sessions::readiness::{
    self, MessageAdmission, Readiness, ReadinessBinding, ReadinessCheck, ReadinessHold,
    ReadyWorkflow,
};
use crate::settings;
use crate::{Core, Error};

/// How many due actions one round checks.
const DUE_BATCH: u16 = 4;
/// How many retry prompts an action may send.
const MAX_RETRY_ATTEMPTS: u8 = 3;

/// The retry prompt a ready lead is sent, with the readiness it was checked under.
struct PublicationRetry {
    ready: ReadyWorkflow,
    prompt: MessageBody,
}

impl Actions<'_> {
    /// Checks up to `DUE_BATCH` due actions against the merge request. A lost race or a busy
    /// lead on one action skips it; any other error ends the round.
    pub async fn run_due(&self, sources: &dyn ReviewListing) -> Result<(), Error> {
        let due = self.core.store().read(move |db| due(db, DUE_BATCH)).await?;
        for work in due {
            let result = check(self.core, sources, work).await;
            if let Err(error) = result
                && !matches!(error, Error::StaleRevision | Error::Conflict | Error::Busy)
            {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) async fn current_action_work(
        &self,
        lead: LeadTarget,
    ) -> Result<Option<ActionWork>, Error> {
        self.core
            .store()
            .read(move |db| work_for_lead(db, lead))
            .await
    }

    pub(crate) async fn record_action_evidence(
        &self,
        work: ActionWork,
        evidence: PublicationEvidence,
        superseded_request: bool,
    ) -> Result<Snapshot<Action>, Error> {
        self.core
            .store()
            .write(move |tx| record_action_check(tx, work, evidence, superseded_request, None))
            .await
    }
}

/// The run's lead as stored, with its merge request; `NotFound` when the lead changed and
/// `Unavailable` when the project is no longer configured.
pub(crate) fn verified_lead(db: &Connection, lead: &LeadTarget) -> Result<MrIdentity, Error> {
    if crate::sessions::lead_for_run(db, lead.run_id())?.as_ref() != Some(lead) {
        return Err(Error::NotFound);
    }
    let identity = queue::identity(db, lead.review_id())?;
    if !queue::configured(db, &identity)? {
        return Err(Error::Unavailable);
    }
    Ok(identity)
}

/// Announces a change to the lead's action, with a notification when `notify` names the action
/// that newly needs input.
pub(crate) fn emit(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    notify: Option<&str>,
) -> Result<(), Error> {
    let mut keys = vec![
        ResourceKey::Action(Some(target.run_id().clone())),
        ResourceKey::Run(Some(target.run_id().clone())),
        ResourceKey::Review(Some(target.review_id().clone())),
        ResourceKey::Queue,
    ];
    if let Some(action) = notify
        && let Some(notification) = record_notification(
            tx,
            Observation {
                source: NotificationSource::Action,
                provider: None,
                occurrence_id: action.to_owned(),
                kind: NotificationKind::ActionNeedsInput,
                review: target.review_id().clone(),
                run: Some(target.run_id().clone()),
                session: Some(target.session_key().clone()),
                event_ref: Some(action.to_owned()),
                label: "Publication outcome needs verification".to_owned(),
                occurred_at_ms: unix_millis().ok_or(Error::Internal)?,
                desktop_episode: None,
            },
        )?
    {
        keys.push(ResourceKey::Notification(Some(notification)));
    }
    queue::advance(tx)?;
    crate::events::record(tx, &keys)?;
    Ok(())
}

/// Reads the merge request for one due action and records what it shows: a deferral when it
/// cannot be read or another account is signed in, the retry prompt for a ready lead, or the
/// check.
async fn check(core: &Core, sources: &dyn ReviewListing, work: ActionWork) -> Result<(), Error> {
    let source = match sources.workflow_snapshot(work.identity.clone()).await {
        Ok(source) => source,
        Err(_) => return defer(core, work, ActionReason::PublicationEvidenceUnavailable).await,
    };
    if source.review.identity != work.identity
        || source.authenticated_actor != work.authenticated_actor
    {
        return defer(core, work, ActionReason::PublicationReviewerChanged).await;
    }
    let evidence = publication_observation(&work, source);
    let incomplete = evidence.approval == Approval::Absent
        || evidence
            .targets
            .iter()
            .any(|target| target.state == Evidence::Absent);
    if evidence.open
        && Some(&evidence.auth_head) == work.action.reviewed_sha.as_ref()
        && retry_possible(&work.action, &evidence)
        && incomplete
    {
        match readiness::ask(core, &work.target, ReadinessCheck::Dispatch).await {
            Ok(Readiness::Ready(ready)) => {
                if ready.latest_user_entry_id != work.action.request_entry
                    || ready.latest_user_turn_id != work.action.turn
                {
                    core.actions()
                        .record_action_evidence(work, evidence, true)
                        .await?;
                    return Ok(());
                }
                let tracker = &core.tool_names()?.issue_tracker;
                if let Some(prompt) = retry_prompt(&work, &evidence, tracker) {
                    let retry = PublicationRetry { ready, prompt };
                    return core
                        .store()
                        .write(move |tx| {
                            record_action_check(tx, work, evidence, false, Some(retry))?;
                            Ok(())
                        })
                        .await;
                }
            }
            Ok(Readiness::Held(ReadinessHold::ActiveWork)) => {
                return defer(core, work, ActionReason::PublicationWorkActive).await;
            }
            _ => {}
        }
    }
    core.actions()
        .record_action_evidence(work, evidence, false)
        .await?;
    Ok(())
}

async fn defer(core: &Core, work: ActionWork, reason: ActionReason) -> Result<(), Error> {
    core.store()
        .write(move |tx| defer_action_check(tx, &work, reason))
        .await
}

/// Whether a retry can happen at all: attempts left, no prompt pending, and nothing unknown on
/// the merge request. Each caller adds its own terms.
fn retry_possible(action: &Action, evidence: &PublicationEvidence) -> bool {
    action.attempts < MAX_RETRY_ATTEMPTS
        && action.pending_submission.is_none()
        && evidence.approval != Approval::Unknown
        && evidence
            .targets
            .iter()
            .all(|target| target.state != Evidence::Unknown)
}

/// The one decision of a check: the state the action takes, its reason, and whether a newly
/// entered `NeedsInput` is announced. `valid_head` is false when the settings, the reviewed head
/// or the merge request's open state moved; `retry` is the lead's readiness when a retry prompt
/// was prepared.
fn next_action_state(
    action: &Action,
    evidence: &PublicationEvidence,
    retry: Option<&ReadyWorkflow>,
    superseded: bool,
    valid_head: bool,
) -> (ActionState, Option<ActionReason>, bool) {
    if !valid_head {
        return (
            ActionState::Cancelled,
            Some(ActionReason::PublicationHeadOrScopeChanged),
            false,
        );
    }
    let complete = evidence
        .targets
        .iter()
        .all(|target| target.state == Evidence::Confirmed)
        && matches!(
            evidence.approval,
            Approval::Confirmed | Approval::NotRequested
        );
    let retry_allowed = retry.is_some_and(|ready| {
        retry_possible(action, evidence)
            && ready.latest_user_entry_id == action.request_entry
            && ready.latest_user_turn_id == action.turn
    });
    if complete {
        (ActionState::Completed, None, false)
    } else if superseded {
        (ActionState::Cancelled, Some(ActionReason::NewInput), false)
    } else if retry_allowed {
        (ActionState::RetryWait, None, false)
    } else {
        (
            ActionState::NeedsInput,
            Some(ActionReason::PublicationOutcomeUnconfirmed),
            action.state != ActionState::NeedsInput,
        )
    }
}

/// Up to `limit` due actions of configured projects, oldest due first, each with its lead.
fn due(db: &Connection, limit: u16) -> Result<Vec<ActionWork>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT a.run_id FROM actions a JOIN action_heads h USING(run_id,action_id)
         JOIN runs q ON q.run_id=a.run_id JOIN reviews r ON r.review_id=q.review_id
         JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE a.state IN ('working','checking','retry_wait','needs_input')
           AND a.due_at_ms<=?1
         ORDER BY a.due_at_ms,a.action_id LIMIT ?2",
    )?;
    let mut rows = statement.query(params![unix_millis().ok_or(Error::Internal)?, limit])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        let run = parse(text(row, 0)?)?;
        let Some(lead) = crate::sessions::lead_for_run(db, &run)? else {
            continue;
        };
        if let Some(item) = work_for_lead(db, lead)? {
            output.push(item);
        }
    }
    Ok(output)
}

fn work_for_lead(db: &Connection, lead: LeadTarget) -> Result<Option<ActionWork>, Error> {
    let identity = verified_lead(db, &lead)?;
    let Some(action) = current(db, lead.run_id())? else {
        return Ok(None);
    };
    let (actor, settings, declared_at_ms) = db.query_row(
                    "SELECT authenticated_actor_id, settings_revision, created_at_ms FROM actions WHERE action_id=?1",
                    [action.id.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get(2)?)),
                )?;
    Ok(Some(ActionWork {
        target: lead,
        identity,
        action,
        authenticated_actor: actor.parse().map_err(|_| Error::Internal)?,
        settings: Revision::try_from(settings).map_err(|_| Error::Internal)?,
        declared_at_ms,
    }))
}

/// Puts an open action's next check off: 10 seconds while the lead's work is active, else a
/// back-off that doubles with each uncertain check. `StaleRevision` when the action moved on.
fn defer_action_check(
    tx: &mut WriteTransaction<'_>,
    work: &ActionWork,
    reason: ActionReason,
) -> Result<(), Error> {
    let when = unix_millis().ok_or(Error::Internal)?;
    let (previous, uncertainty): (Option<String>, u8) = tx
        .query_row(
            "SELECT reason,uncertainty_checks FROM actions WHERE action_id=?1 AND revision=?2
             AND state IN ('working','checking','retry_wait','needs_input')",
            params![
                work.action.id.as_str(),
                work.action.revision.as_sqlite_integer()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| Error::StaleRevision)?;
    let delay = if reason == ActionReason::PublicationWorkActive {
        10_000
    } else {
        10_000_i64 << uncertainty.min(3)
    };
    let changed = tx.execute(
        "UPDATE actions SET due_at_ms=?2,reason=?3,uncertainty_checks=min(uncertainty_checks+1,4)
         WHERE action_id=?1 AND revision=?4
           AND state IN ('working','checking','retry_wait','needs_input')",
        params![
            work.action.id.as_str(),
            when.saturating_add(delay),
            reason.as_str(),
            work.action.revision.as_sqlite_integer()
        ],
    )?;
    if changed == 0 {
        return Err(Error::StaleRevision);
    }
    if previous.as_deref() != Some(reason.as_str()) {
        crate::events::record(
            tx,
            &[ResourceKey::Action(Some(work.target.run_id().clone()))],
        )?;
    }
    Ok(())
}

/// Records a check of the run's current action: each target's and the approval's evidence, the
/// state `next_action_state` decides, the next due time, and for `RetryWait` the retry prompt's
/// admission. A completed or cancelled action is returned as it is.
fn record_action_check(
    tx: &mut WriteTransaction<'_>,
    work: ActionWork,
    evidence: PublicationEvidence,
    superseded: bool,
    retry: Option<PublicationRetry>,
) -> Result<Snapshot<Action>, Error> {
    let db = &**tx;
    if verified_lead(db, &work.target)? != work.identity
        || evidence.actor != work.authenticated_actor
    {
        return Err(Error::Conflict);
    }
    let action = current(db, work.target.run_id())?.ok_or(Error::NotFound)?;
    if action.id != work.action.id
        || action.revision != work.action.revision
        || evidence.targets.len() != action.targets.len()
    {
        return Err(Error::StaleRevision);
    }
    if matches!(
        action.state,
        ActionState::Completed | ActionState::Cancelled
    ) {
        return snapshot(db, action);
    }
    let id = action.id.as_str();
    let checked = evidence.checked_at_ms;
    let revision = action
        .revision
        .checked_add(1)
        .ok_or(Error::Internal)?
        .as_sqlite_integer();
    let valid_head = work.settings == settings::revision(db)?
        && action.reviewed_sha.as_ref() == Some(&evidence.auth_head)
        && evidence.open
        && at_open_head(db, &work.target, evidence.auth_head.as_str())?;
    if valid_head {
        for (index, observed) in evidence.targets.iter().enumerate() {
            observe_target_evidence(db, id, (index + 1) as i64, observed, checked)?;
        }
        if evidence.approval != Approval::NotRequested {
            observe_approval(db, id, evidence.approval, checked)?;
        }
    }
    let (state, reason, notify) = next_action_state(
        &action,
        &evidence,
        retry.as_ref().map(|retry| &retry.ready),
        superseded,
        valid_head,
    );
    // Asking the reviewer acts on the lead being absent, so it waits while a polled lead's
    // companion is neither live nor gone; the publication stays due and is checked again.
    if state == ActionState::NeedsInput && presence_unknown(db, &work.target)? {
        return Err(Error::Busy);
    }
    let unknown = evidence.approval == Approval::Unknown
        || evidence
            .targets
            .iter()
            .any(|target| target.state == Evidence::Unknown);
    let uncertainty: u8 = db.query_row(
        "SELECT uncertainty_checks FROM actions WHERE action_id=?1",
        [id],
        |row| row.get(0),
    )?;
    let next_uncertainty = if state == ActionState::NeedsInput && unknown {
        uncertainty.saturating_add(1).min(4)
    } else {
        0
    };
    let next = if state == ActionState::NeedsInput {
        Some(checked.saturating_add(if unknown {
            10_000_i64 << uncertainty.min(3)
        } else {
            60_000
        }))
    } else {
        None
    };
    let submission: Option<SubmissionId> = if state == ActionState::RetryWait {
        Some(parse(&Uuid::new_v4().to_string())?)
    } else {
        None
    };
    db.execute(
        "UPDATE actions SET state=?2,reason=?3,revision=?4,checked_at_ms=?5,updated_at_ms=max(updated_at_ms,?5),
            due_at_ms=?6,uncertainty_checks=?7,
            pending_submission_id=coalesce(?8,pending_submission_id)
         WHERE action_id=?1 AND state=?9 AND revision=?10",
        params![id,state.as_str(),reason.map(ActionReason::as_str),revision,checked,next,next_uncertainty,
            submission.as_ref().map(|id|id.as_str()),action.state.as_str(),action.revision.as_sqlite_integer()],
    )?;
    if let (Some(submission), Some(retry)) = (submission, retry) {
        admit_automatic_message(
            tx,
            MessageAdmission {
                target: work.target.clone(),
                submission,
                body: retry.prompt,
                binding: ReadinessBinding::Action(action.id.clone()),
                settings: work.settings,
                head: evidence.auth_head,
                ready: retry.ready,
            },
        )?;
    }
    emit(tx, &work.target, notify.then_some(id))?;
    let result = by_id(tx, work.target.run_id(), id)?.ok_or(Error::Internal)?;
    snapshot(tx, result)
}

/// Records what a check saw on one target; a confirmed target stays as it is.
fn observe_target_evidence(
    db: &Connection,
    action: &str,
    ordinal: i64,
    observed: &TargetObservation,
    checked: i64,
) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE action_targets SET evidence_state=?3,note_id=?4,observed_at_ms=?5
         WHERE action_id=?1 AND ordinal=?2 AND evidence_state<>'confirmed'",
    )?
    .execute(params![
        action,
        ordinal,
        observed.state.to_string(),
        observed.note_id,
        checked
    ])?;
    Ok(())
}

/// Records what a check saw of the requested approval; a confirmed approval is kept unless the
/// check saw it absent.
fn observe_approval(
    db: &Connection,
    action: &str,
    approval: Approval,
    checked: i64,
) -> Result<(), Error> {
    db.execute(
        "UPDATE actions SET approval_state=?2,approval_observed_at_ms=?3
         WHERE action_id=?1 AND (approval_state<>'confirmed' OR ?2<>'unknown')",
        params![action, approval.to_string(), checked],
    )?;
    Ok(())
}

/// The retry prompt, with `tracker`, the issue tracker's name, in the operations it forbids.
fn retry_prompt(
    work: &ActionWork,
    evidence: &PublicationEvidence,
    tracker: &str,
) -> Option<MessageBody> {
    let mut prompt = format!(
        "Continue only the publication explicitly authorized by the original ReviewQ request. \
         Action {}, requested in turn {}, user entry {}, reviewed SHA {}. \
         Read the exact original instruction. Independently verify the source head and \
         authenticated account before acting. If either changed or the exact original body \
         cannot be recovered, stop. Reconcile after the attempt. Do not repeat confirmed \
         targets, edit existing notes, resolve threads, merge, change {tracker}, or perform any \
         additional operation.",
        work.action.id,
        work.action.turn.as_ref()?,
        work.action.request_entry.as_ref()?,
        evidence.auth_head,
    );
    for (target, observed) in work.action.targets.iter().zip(&evidence.targets) {
        if observed.state == Evidence::Absent {
            prompt.push_str(&format!(
                "\nPublish the exact original UTF-8 body with SHA-256 {} to {}.",
                target.body_sha256,
                target
                    .discussion_id
                    .as_deref()
                    .unwrap_or("a top-level MR comment")
            ));
        }
    }
    if evidence.approval == Approval::Absent {
        prompt.push_str(
            "\nComplete the explicitly requested approval for this authenticated account and SHA.",
        );
    }
    MessageBody::new(&prompt).ok()
}
