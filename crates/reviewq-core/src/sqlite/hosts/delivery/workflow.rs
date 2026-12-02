use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::{emit_delivery, find_receipt, insert_intent, request_digest, validate_target};
use crate::access::{Actor, AppError};
use crate::hosts::identity::{HostProvider, LeadTarget};
use crate::hosts::{DeliveryClaim, DeliveryOutcome, MessagePurpose, SubmitMessage};
use crate::sqlite::followups::work::CODEX_CONTEXT_READY;
use crate::sqlite::hosts::bytes;
use crate::sqlite::queue::{identity_for_review, parse, text};
use crate::sqlite::workspace::{actor_key, advance_queue, settings_revision};
use crate::workflow::{
    ReadyWorkflow, SelectedDiscussion, WorkflowAdmission, WorkflowBinding, WorkflowGuard,
    WorkflowRequirement, WorkflowRequirements,
};

pub(crate) fn admit_workflow(
    tx: &mut WriteTransaction<'_>,
    command: WorkflowAdmission,
) -> Result<DeliveryId, AppError> {
    let authority_revision = authority_revision(tx, &command.binding)?;
    let guard = WorkflowGuard {
        authority_revision,
        binding: command.binding,
        settings: command.settings,
        head: command.head,
        ready: command.ready,
    };
    let (operation, batch, action, recovery) = match &guard.binding {
        WorkflowBinding::Action(id) => ("publication_retry", None, Some(id.as_str()), None),
        WorkflowBinding::Followup(id) => ("followup_dispatch", Some(id.as_str()), None, None),
        WorkflowBinding::Recovery(auth) => {
            ("codex_recovery", None, None, Some(auth.episode.as_str()))
        }
    };
    if guard.ready.model.is_empty()
        || guard.ready.model.len() > 128
        || guard.ready.effort.is_empty()
        || guard.ready.effort.len() > 64
        || batch.is_some_and(|id| id.is_empty() || id.len() > 512)
    {
        return Err(AppError::InvalidRequest);
    }
    let actor = Actor::local_operator();
    let target = validate_target(tx, &actor, command.target.target())?;
    if target != command.target {
        return Err(AppError::Conflict);
    }
    let input = SubmitMessage {
        target,
        submission_id: command.submission,
        text: command.body,
        purpose: guard.binding.message_purpose(),
        report_ref: None,
    };
    let digest = workflow_digest(&guard, &input);
    if let Some((id, previous)) =
        find_receipt(tx, &actor_key(&actor), operation, &input.submission_id)?
    {
        if previous.as_slice() != digest {
            return Err(AppError::IdempotencyConflict);
        }
        return Ok(id);
    }
    if !current(tx, &input.target, &input.submission_id, &guard)? {
        return Err(AppError::StaleRevision);
    }
    let (id, _) = insert_intent(tx, &actor, &input, operation, &digest, None, batch)?;
    tx.execute(
        "INSERT INTO workflow_dispatch(delivery_id,review_id,action_id,batch_id,settings_revision,head_sha,
              model,effort,latest_user_entry_id,latest_user_turn_id,authority_revision,recovery_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![id.as_str(),input.target.review_id().as_str(),action,batch,guard.settings.as_sqlite_integer(),
            guard.head.as_str(),guard.ready.model,guard.ready.effort,
            guard.ready.latest_user_entry_id.as_ref().map(|id|id.as_str()),
            guard.ready.latest_user_turn_id.as_ref().map(|id|id.as_str()), guard.authority_revision.as_sqlite_integer(),recovery],
    )?;
    emit_delivery(tx, input.target.target())?;
    Ok(id)
}

pub(in crate::sqlite::hosts) fn authorize_followup_dispatch(
    db: &Connection,
    claim: DeliveryClaim,
    pending_threads: Vec<AgentSessionId>,
) -> Result<(), AppError> {
    let target = &claim.target;
    let identity = target.binding().identity();
    if claim.purpose != MessagePurpose::ThreadFollowup || identity.provider() != HostProvider::Codex
    {
        return Err(AppError::Forbidden);
    }
    if !pending_threads.is_empty() {
        let ids: Vec<_> = pending_threads.iter().map(AgentSessionId::as_str).collect();
        let ids = serde_json::to_string(&ids).map_err(|_| AppError::Internal)?;
        let pending: bool = db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM json_each(?3) pending CROSS JOIN sessions s
             WHERE s.run_id=?1 AND s.provider='codex' AND s.profile=?2 AND s.native_id=pending.value)",
        )?.query_row(params![target.run_id().as_str(), bytes(identity.profile()), ids], |row| row.get(0))?;
        if pending {
            return Err(AppError::PreconditionFailed);
        }
    }
    super::authorize_dispatch(db, claim)
}

fn workflow_digest(guard: &WorkflowGuard, input: &SubmitMessage) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(request_digest(input));
    let binding = match &guard.binding {
        WorkflowBinding::Action(action) => action.as_str(),
        WorkflowBinding::Followup(batch) => batch,
        WorkflowBinding::Recovery(auth) => auth.episode.as_str(),
    };
    for field in [
        binding,
        guard.head.as_str(),
        guard.ready.model.as_str(),
        guard.ready.effort.as_str(),
        guard
            .ready
            .latest_user_entry_id
            .as_ref()
            .map_or("", |id| id.as_str()),
        guard
            .ready
            .latest_user_turn_id
            .as_ref()
            .map_or("", |id| id.as_str()),
    ] {
        update_framed(&mut digest, field.as_bytes());
    }
    digest.update(guard.settings.get().to_be_bytes());
    digest.finalize().into()
}

pub(super) fn read_guard(
    db: &Connection,
    id: &DeliveryId,
) -> Result<Option<WorkflowGuard>, AppError> {
    let mut statement = db.prepare_cached(
        "SELECT action_id,batch_id,settings_revision,head_sha,model,effort,latest_user_entry_id,latest_user_turn_id,authority_revision,recovery_id
         FROM workflow_dispatch WHERE delivery_id=?1",
    )?;
    let mut rows = statement.query([id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let binding = match (
        row.get::<_, Option<String>>(0)?,
        row.get::<_, Option<String>>(1)?,
        row.get::<_, Option<String>>(9)?,
    ) {
        (Some(action), None, None) => WorkflowBinding::Action(parse(&action)?),
        (None, Some(batch), None) => WorkflowBinding::Followup(batch),
        (None, None, Some(id)) => {
            WorkflowBinding::Recovery(crate::sqlite::hosts::recovery::read_authorization(db, &id)?)
        }
        _ => return Err(AppError::Internal),
    };
    Ok(Some(WorkflowGuard {
        binding,
        authority_revision: Revision::try_from(row.get::<_, i64>(8)?)
            .map_err(|_| AppError::Internal)?,
        settings: Revision::try_from(row.get::<_, i64>(2)?).map_err(|_| AppError::Internal)?,
        head: parse(text(row, 3)?)?,
        ready: ReadyWorkflow {
            model: row.get(4)?,
            effort: row.get(5)?,
            latest_user_entry_id: row
                .get::<_, Option<String>>(6)?
                .as_deref()
                .map(parse)
                .transpose()?,
            latest_user_turn_id: row
                .get::<_, Option<String>>(7)?
                .as_deref()
                .map(parse)
                .transpose()?,
        },
    }))
}

pub(super) fn current(
    db: &Connection,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &WorkflowGuard,
) -> Result<bool, AppError> {
    if settings_revision(db)? != guard.settings
        || authority_revision(db, &guard.binding)? != guard.authority_revision
    {
        return Ok(false);
    }
    let open: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM reviews r JOIN configured_projects p USING(origin,project_id)
         WHERE r.review_id=?1 AND r.head_sha=?2 AND r.state='open')
         AND NOT EXISTS(SELECT 1 FROM messages m JOIN outbox o ON o.delivery_id=m.message_id
             WHERE m.run_id=?3 AND m.session_key=?4 AND m.purpose IN ('user','report_feedback')
               AND m.state IN ('queued','dispatching','uncertain'))
         AND NOT EXISTS(SELECT 1 FROM sessions WHERE run_id=?3 AND (host_questions=1 OR host_activity='blocked'))",
        params![target.review_id().as_str(),guard.head.as_str(),
                target.run_id().as_str(),target.session_key().as_str()],|row|row.get(0),
    )?;
    if !open {
        return Ok(false);
    }
    match &guard.binding {
        WorkflowBinding::Recovery(auth)=>crate::sqlite::hosts::recovery::current(db,target,submission,auth),
        WorkflowBinding::Action(action) => Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM action_heads h JOIN actions a USING(run_id,action_id)
             WHERE h.run_id=?1 AND a.action_id=?2 AND a.lead_session_key=?3
               AND a.pending_submission_id=?4 AND a.reviewed_sha=?5 AND a.request_entry_id=?6
               AND a.native_turn_id=?7 AND a.settings_revision=?8 AND a.authority_verified=1
               AND a.state='retry_wait')",
            params![target.run_id().as_str(),action.as_str(),target.session_key().as_str(),
                submission.as_str(),guard.head.as_str(),
                guard.ready.latest_user_entry_id.as_ref().map(|id|id.as_str()),
                guard.ready.latest_user_turn_id.as_ref().map(|id|id.as_str()),guard.settings.as_sqlite_integer()],
            |row|row.get(0),
        )?),
        WorkflowBinding::Followup(batch) => Ok(db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM followup_batches b JOIN followup_monitors m USING(review_id)
             LEFT JOIN report_heads h ON h.run_id=b.run_id
             WHERE b.batch_id=?1 AND b.review_id=?2 AND b.run_id=?3 AND b.lead_session_key=?4
               AND b.submission_id=?5 AND b.source_sha=?6 AND b.authority_verified=1 AND b.state='reserved'
               AND b.holds_slot=1 AND m.binding_verified=1 AND m.run_id=b.run_id AND m.generation=b.generation
               AND m.reason IS NULL AND (m.state='enabled' AND coalesce(m.policy_override,
                 (SELECT automatic FROM followup_preferences WHERE singleton=1),0)=1
                 OR b.manual_requested=1 AND m.state IN ('enabled','paused'))
               AND b.base_receipt_id IS h.receipt_id AND b.disposition_version=coalesce(h.disposition_version,0)
               AND NOT EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id=b.run_id
                   AND p.kind='full_review' AND p.state<>'closed')
               AND {CODEX_CONTEXT_READY})"),
            params![batch,target.review_id().as_str(),target.run_id().as_str(),target.session_key().as_str(),
                submission.as_str(),guard.head.as_str()],|row|row.get(0),
        )?),
    }
}

fn authority_revision(db: &Connection, binding: &WorkflowBinding) -> Result<Revision, AppError> {
    let (query, id) = match binding {
        WorkflowBinding::Recovery(auth) => (
            "SELECT revision FROM recovery_episodes WHERE episode_id=?1",
            auth.episode.as_str(),
        ),
        WorkflowBinding::Action(id) => (
            "SELECT revision FROM actions WHERE action_id=?1 AND authority_verified=1",
            id.as_str(),
        ),
        WorkflowBinding::Followup(id) => (
            "SELECT lease_fence FROM followup_batches WHERE batch_id=?1 AND authority_verified=1",
            id.as_str(),
        ),
    };
    let revision: i64 = db
        .prepare_cached(query)?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(AppError::Forbidden)?;
    if revision <= 0 {
        return Err(AppError::Forbidden);
    }
    Revision::try_from(revision).map_err(|_| AppError::Internal)
}

pub(super) fn requirements(
    db: &Connection,
    lead: &LeadTarget,
    guard: &WorkflowGuard,
) -> Result<WorkflowRequirements, AppError> {
    let identity = identity_for_review(db, lead.review_id())?;
    match &guard.binding {
        WorkflowBinding::Recovery(auth) => {
            crate::sqlite::hosts::recovery::requirements(db, identity, auth)
        }
        WorkflowBinding::Action(id) => {
            let (reviewer, approval): (String, String) = db.query_row(
                "SELECT authenticated_actor_id,approval_state FROM actions WHERE action_id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let mut statement = db.prepare_cached(
                "SELECT body_sha256,discussion_id FROM action_targets
                 WHERE action_id=?1 AND evidence_state='absent' ORDER BY ordinal",
            )?;
            let mut rows = statement.query([id.as_str()])?;
            let mut remaining = Vec::new();
            while let Some(row) = rows.next()? {
                remaining.push(crate::actions::CommentTarget {
                    hash: parse(text(row, 0)?)?,
                    discussion: row.get(1)?,
                });
            }
            let approval_pending = approval == "absent";
            if remaining.is_empty() && !approval_pending {
                return Err(AppError::Conflict);
            }
            Ok(WorkflowRequirements {
                identity,
                reviewer_id: reviewer.parse().map_err(|_| AppError::Internal)?,
                requirement: WorkflowRequirement::Publication {
                    remaining_targets: remaining,
                    approval_pending,
                },
            })
        }
        WorkflowBinding::Followup(batch) => {
            use std::collections::{BTreeMap, BTreeSet};

            use crate::sqlite::followups::work::FrozenManifest;

            let (manifest,reviewer):(String,String)=db.query_row(
                "SELECT b.private_manifest,m.reviewer_id FROM followup_batches b JOIN followup_monitors m USING(review_id)
                 WHERE b.batch_id=?1 AND b.review_id=?2",
                params![batch,lead.review_id().as_str()],|row|Ok((row.get(0)?,row.get(1)?)),
            )?;
            let manifest: FrozenManifest =
                serde_json::from_str(&manifest).map_err(|_| AppError::Internal)?;
            let mut matched: BTreeMap<String, BTreeSet<crate::workflow::SelectedNote>> =
                BTreeMap::new();
            for observation in manifest.observations {
                let values = matched.entry(observation.discussion_id).or_default();
                values.extend(observation.originals.into_iter().map(|note| {
                    crate::workflow::SelectedNote {
                        note_id: note.note_id,
                        reviewer_id: note.reviewer_id,
                    }
                }));
            }
            let discussions = matched
                .into_iter()
                .map(|(discussion_id, originals)| SelectedDiscussion {
                    discussion_id,
                    originals: originals.into_iter().collect(),
                })
                .collect::<Vec<_>>();
            if discussions.is_empty() || discussions.iter().any(|item| item.originals.is_empty()) {
                return Err(AppError::Conflict);
            }
            let reviewer_id = reviewer.parse().map_err(|_| AppError::Internal)?;
            let configured_reviewers =
                crate::sqlite::followups::observations::monitored_reviewers(db, reviewer_id)?;
            Ok(WorkflowRequirements {
                identity,
                reviewer_id,
                requirement: WorkflowRequirement::Followup {
                    discussions,
                    configured_reviewers,
                },
            })
        }
    }
}

pub(super) fn advance(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &WorkflowGuard,
    outcome: &DeliveryOutcome,
    timestamp: i64,
) -> Result<(), AppError> {
    if matches!(outcome, DeliveryOutcome::Uncertain) {
        return uncertain(tx, target, submission, guard, timestamp);
    }
    let (turn, rejected) = match outcome {
        DeliveryOutcome::Started(input) => (Some(input.turn_id.as_str()), false),
        DeliveryOutcome::Rejected => (None, true),
        _ => return Ok(()),
    };
    let resource = match &guard.binding {
        WorkflowBinding::Recovery(auth) => {
            return crate::sqlite::hosts::recovery::advance(
                tx, target, submission, auth, outcome, timestamp,
            );
        }
        WorkflowBinding::Followup(batch) => {
            let changed = if rejected {
                tx.execute(
                    "UPDATE followup_batches SET state='reconciliation',holds_slot=0,
                      hold_reason='followup_native_delivery_rejected'
                     WHERE batch_id=?1 AND state='reserved' AND submission_id=?2 AND authority_verified=1",
                    params![batch,submission.as_str()],
                )?
            } else {
                tx.execute(
                    "UPDATE followup_batches SET state='executing',native_turn_id=?3,hold_reason=NULL
                     WHERE batch_id=?1 AND state='reserved' AND submission_id=?2 AND authority_verified=1",
                    params![batch,submission.as_str(),turn],
                )?
            };
            if rejected && changed != 0 {
                crate::sqlite::followups::observations::retry_batch(
                    tx,
                    target.review_id(),
                    batch,
                    timestamp,
                )?;
            } else if changed != 0 {
                crate::sqlite::ledger::passes::open_for_batch(
                    tx,
                    target.review_id(),
                    batch,
                    timestamp,
                )?;
            }
            (changed != 0).then_some(ResourceKey::Followup(Some(target.review_id().clone())))
        }
        WorkflowBinding::Action(action) => {
            let changed = tx.execute(
                "UPDATE actions SET pending_submission_id=NULL,
                   state=CASE WHEN state IN ('cancelled','completed') THEN state WHEN ?3 IS NULL THEN 'needs_input' ELSE 'checking' END,
                   last_executed_submission_id=CASE WHEN ?3 IS NULL THEN last_executed_submission_id ELSE ?2 END,
                   last_executed_turn_id=coalesce(?3,last_executed_turn_id),
                   due_at_ms=CASE WHEN state IN ('cancelled','completed') THEN NULL ELSE ?4 END,
                   reason=CASE WHEN state IN ('cancelled','completed') THEN reason WHEN ?3 IS NULL THEN 'publication_delivery_rejected' ELSE NULL END,
                   revision=revision+1,updated_at_ms=max(updated_at_ms,?5)
                 WHERE action_id=?1 AND pending_submission_id=?2 AND authority_verified=1",
                params![action.as_str(),submission.as_str(),turn,timestamp.saturating_add(10_000),timestamp],
            )?;
            (changed != 0).then_some(ResourceKey::Action(Some(target.run_id().clone())))
        }
    };
    if let Some(resource) = resource {
        advance_queue(tx)?;
        crate::events::record(
            tx,
            &[
                resource,
                ResourceKey::Queue,
                ResourceKey::Review(Some(target.review_id().clone())),
            ],
        )?;
    }
    Ok(())
}

fn uncertain(
    tx: &mut WriteTransaction<'_>,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &WorkflowGuard,
    time: i64,
) -> Result<(), AppError> {
    let resource = match &guard.binding {
        WorkflowBinding::Recovery(auth) => {
            return crate::sqlite::hosts::recovery::advance(
                tx,
                target,
                submission,
                auth,
                &DeliveryOutcome::Uncertain,
                time,
            );
        }
        WorkflowBinding::Action(action) => {
            let changed=tx.execute(
                "UPDATE actions SET state='needs_input',reason='publication_delivery_uncertain',due_at_ms=?3,
                    revision=revision+1,updated_at_ms=max(updated_at_ms,?4)
                 WHERE action_id=?1 AND pending_submission_id=?2 AND authority_verified=1
                   AND state NOT IN ('cancelled','completed') AND reason IS NOT 'publication_delivery_uncertain'",
                params![action.as_str(),submission.as_str(),time.saturating_add(60_000),time],
            )?;
            (changed != 0).then_some(ResourceKey::Action(Some(target.run_id().clone())))
        }
        WorkflowBinding::Followup(batch) => {
            let changed=tx.execute(
                "UPDATE followup_batches SET hold_reason='followup_delivery_uncertain'
                 WHERE batch_id=?1 AND submission_id=?2 AND state='reserved' AND authority_verified=1
                   AND hold_reason IS NOT 'followup_delivery_uncertain'",
                params![batch,submission.as_str()],
            )?;
            (changed != 0).then_some(ResourceKey::Followup(Some(target.review_id().clone())))
        }
    };
    if let Some(resource) = resource {
        advance_queue(tx)?;
        crate::events::record(tx, &[resource, ResourceKey::Queue])?;
    }
    Ok(())
}
