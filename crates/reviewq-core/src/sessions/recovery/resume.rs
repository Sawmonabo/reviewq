//! Resuming a lead after a failed turn: reserving the recovery message, the checks that it
//! still holds, and what its delivery outcome moves.

use std::sync::LazyLock;

use reviewq_protocol::ids::{ReportHash, SubmissionId};
use reviewq_protocol::tools::Tool;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use uuid::Uuid;

use super::{IN_SCOPE, emit, preferences};
use crate::followups::adopt_resumed_turn;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::reports::reminder::Rules;
use crate::rows::{listed, parse};
use crate::sessions::readiness::admit_automatic_message;
use crate::sessions::readiness::{
    MessageAdmission, ReadinessBinding, ReadinessRequirements, ReadyWorkflow, Requirement,
};
use crate::sessions::recovery::RecoveryStore;
use crate::sessions::recovery::{
    Candidate, PreparedRecovery, RecoveryAuthorization, RecoveryKind, RecoveryReason,
};
use crate::sessions::{
    DeliveryClaim, DeliveryOutcome, DeliveryState, DeliveryWork, MessageBody, MessagePurpose,
};
use crate::{Core, Error, settings};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;

static READY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "
   NOT EXISTS(SELECT 1 FROM messages m JOIN outbox o ON o.delivery_id=m.message_id
      WHERE m.run_id=e.run_id AND m.state IN ({pending})
        AND (e.delivery_id IS NULL OR m.message_id<>e.delivery_id))
   AND NOT EXISTS(SELECT 1 FROM sessions s WHERE s.run_id=e.run_id
        AND (s.questions_pending=1 OR s.state IN ('blocked','working')))
   AND NOT EXISTS(SELECT 1 FROM action_heads h JOIN actions a USING(run_id,action_id)
       WHERE h.run_id=e.run_id AND a.state IN ('working','checking','retry_wait'))
   AND NOT EXISTS(SELECT 1 FROM followup_batches b WHERE b.run_id=e.run_id AND b.authority_verified=1
       AND (b.state='reserved' OR b.state='executing' AND (
          coalesce(b.continuation_turn_id,b.agent_turn_id)<>e.failed_turn_id OR
          NOT EXISTS(SELECT 1 FROM followup_monitors monitor WHERE monitor.review_id=b.review_id
             AND monitor.run_id=b.run_id AND monitor.generation=b.generation AND monitor.state='enabled'
             AND monitor.binding_verified=1 AND coalesce(monitor.policy_override,
                (SELECT automatic FROM followup_preferences WHERE singleton=1),0)=1)
       )))",
        pending = listed(DeliveryState::PENDING),
    )
});

pub(super) fn reserve(
    tx: &mut WriteTransaction<'_>,
    input: PreparedRecovery,
    rules: &Rules,
) -> Result<(), Error> {
    let PreparedRecovery {
        candidate,
        authorization,
        ready,
        reviewer,
    } = input;
    let db = &**tx;
    let lead = &candidate.lead;
    if !preferences(db)?.automatic
        || settings::revision(db)? != candidate.settings
        || crate::sessions::lead_for_run(db, lead.run_id())?.as_ref() != Some(lead)
        || authorization.episode != candidate.episode.id
        || authorization.failed_turn != candidate.episode.turn
        || authorization.kind != candidate.episode.kind
        || candidate.account.as_ref() != Some(&authorization.account)
        || authorization.kind != RecoveryKind::ModelCapacity
            && candidate.prior_capacity.as_ref() == Some(&authorization.capacity)
    {
        return Err(Error::StaleRevision);
    }
    let occupied: i64 = db.query_row(
        "SELECT count(*) FROM recovery_episodes WHERE state IN ('queued','uncertain')",
        [],
        |row| row.get(0),
    )?;
    if occupied >= 2 {
        return Err(Error::Busy);
    }
    let now = unix_millis().ok_or(Error::Internal)?;
    let lead_ready = READY.as_str();
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM recovery_episodes e JOIN reviews r USING(review_id)
           WHERE e.episode_id=?1 AND e.run_id=?2 AND e.lead_session_key=?3 AND e.revision=?4
             AND e.state='waiting' AND e.due_at_ms<=?5 AND e.head_sha=?6 AND ({IN_SCOPE}) AND ({lead_ready}))"
    );
    let eligible: bool = db.query_row(
        &sql,
        params![
            candidate.episode.id,
            lead.run_id().as_str(),
            lead.session_key().as_str(),
            candidate.episode.revision.as_sqlite_integer(),
            now,
            candidate.head.as_str()
        ],
        |row| row.get(0),
    )?;
    if !eligible {
        return Err(Error::StaleRevision);
    }
    let mut prompt = format!(
        "Resume the interrupted private ReviewQ review using the previously established scope. Continue the unfinished analysis. {} Close the review with {} once it is complete.",
        rules.private_work(),
        Tool::SubmitReview.as_str(),
    );
    rules.append(&mut prompt);
    let submission: SubmissionId = parse(&Uuid::new_v4().to_string())?;
    db.execute(
        "UPDATE recovery_episodes SET state='queued',revision=revision+1,reason=NULL,due_at_ms=NULL,
          submission_id=?2,capacity_hash=?3,model_provider=?4,root_turn_id=?5,reviewer_id=?6
         WHERE episode_id=?1",
        params![candidate.episode.id,submission.as_str(),authorization.capacity.as_str(),authorization.model_provider,
            authorization.root_turn.as_str(),reviewer.to_string()],
    )?;
    let delivery = admit_automatic_message(
        tx,
        MessageAdmission {
            target: lead.clone(),
            submission,
            body: MessageBody::new(&prompt)?,
            binding: ReadinessBinding::Recovery(authorization),
            settings: candidate.settings,
            head: candidate.head,
            ready,
        },
    )?;
    tx.execute(
        "UPDATE recovery_episodes SET delivery_id=?2 WHERE episode_id=?1",
        params![candidate.episode.id, delivery.as_str()],
    )?;
    emit(tx, lead)
}

pub(in crate::sessions) fn current(
    db: &Connection,
    lead: &LeadTarget,
    submission: &SubmissionId,
    auth: &RecoveryAuthorization,
) -> Result<bool, Error> {
    if !preferences(db)?.automatic {
        return Ok(false);
    }
    let ready = READY.as_str();
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM recovery_episodes e JOIN reviews r USING(review_id)
           WHERE e.episode_id=?1 AND e.review_id=?2 AND e.run_id=?3 AND e.lead_session_key=?4
             AND e.submission_id=?5 AND e.failed_turn_id=?6 AND e.state='queued' AND ({IN_SCOPE}) AND ({ready}))"
    );
    Ok(db.query_row(
        &sql,
        params![
            auth.episode,
            lead.review_id().as_str(),
            lead.run_id().as_str(),
            lead.session_key().as_str(),
            submission.as_str(),
            auth.failed_turn.as_str()
        ],
        |row| row.get(0),
    )?)
}

pub(in crate::sessions) fn read_authorization(
    db: &Connection,
    id: &str,
) -> Result<RecoveryAuthorization, Error> {
    let (turn,root,kind,account,capacity,provider)=db.query_row(
        "SELECT failed_turn_id,root_turn_id,kind,account_hash,capacity_hash,model_provider FROM recovery_episodes WHERE episode_id=?1",
        [id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
            row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?)),
    )?;
    Ok(RecoveryAuthorization {
        episode: id.to_owned(),
        failed_turn: parse(&turn)?,
        root_turn: parse(&root)?,
        kind: parse(&kind)?,
        account: parse(&account)?,
        capacity: parse(&capacity)?,
        model_provider: provider,
    })
}

pub(in crate::sessions) fn requirements(
    db: &Connection,
    identity: MrIdentity,
    auth: &RecoveryAuthorization,
) -> Result<ReadinessRequirements, Error> {
    let reviewer: String = db.query_row(
        "SELECT reviewer_id FROM recovery_episodes WHERE episode_id=?1",
        [&auth.episode],
        |row| row.get(0),
    )?;
    Ok(ReadinessRequirements {
        identity,
        reviewer_id: reviewer.parse().map_err(|_| Error::Internal)?,
        requirement: Requirement::Recovery,
    })
}

pub(in crate::sessions) fn refresh_allowance(
    db: &Connection,
    claim: &DeliveryClaim,
    hash: &ReportHash,
) -> Result<(), Error> {
    let DeliveryWork::Dispatch {
        workflow: Some(guard),
        ..
    } = &claim.work
    else {
        return Err(Error::Conflict);
    };
    let ReadinessBinding::Recovery(auth) = &guard.binding else {
        return Err(Error::Conflict);
    };
    if claim.purpose != MessagePurpose::Recovery {
        return Err(Error::Conflict);
    }
    db.execute(
        "UPDATE recovery_episodes AS e SET capacity_hash=?3 WHERE episode_id=?1 AND delivery_id=?2
           AND state='queued' AND capacity_hash=?4 AND revision=?5 AND resumed_turn_id IS NULL
           AND (kind='model_capacity' OR NOT EXISTS(SELECT 1 FROM recovery_episodes p WHERE p.run_id=e.run_id
                AND p.lead_session_key=e.lead_session_key AND p.kind=e.kind AND p.capacity_hash=?3 AND p.resumed_turn_id IS NOT NULL))",
        params![auth.episode,claim.delivery_id.as_str(),hash.as_str(),auth.capacity.as_str(),guard.authority_revision.as_sqlite_integer()],
    )?;
    Ok(())
}

pub(in crate::sessions) fn advance(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    submission: &SubmissionId,
    auth: &RecoveryAuthorization,
    result: &DeliveryOutcome,
) -> Result<(), Error> {
    let (state, reason, turn) = match result {
        DeliveryOutcome::Started(input) => ("started", None, Some(input.turn_id.as_str())),
        DeliveryOutcome::Uncertain => (
            "uncertain",
            Some(RecoveryReason::DeliveryUncertain.as_str()),
            None,
        ),
        DeliveryOutcome::Rejected => (
            "cancelled",
            Some(RecoveryReason::DispatchRejected.as_str()),
            None,
        ),
        _ => return Ok(()),
    };
    let changed=tx.execute(
        "UPDATE recovery_episodes SET state=CASE WHEN state IN ('cancelled','disabled','complete') THEN state ELSE ?3 END,
            reason=CASE WHEN state IN ('cancelled','disabled','complete') THEN reason ELSE ?4 END,
            resumed_turn_id=coalesce(resumed_turn_id,?5),due_at_ms=NULL,revision=revision+1,
            attempted_count=attempted_count+CASE WHEN ?5 IS NOT NULL AND resumed_turn_id IS NULL THEN 1 ELSE 0 END
         WHERE episode_id=?1 AND submission_id=?2 AND (state IS NOT ?3 OR reason IS NOT ?4 OR resumed_turn_id IS NOT ?5)",
        params![auth.episode,submission.as_str(),state,reason,turn],
    )?;
    if let Some(turn) = turn {
        let resumed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_episodes e WHERE e.episode_id=?1 AND e.state='started'
               AND e.submission_id=?2 AND e.resumed_turn_id=?3)",
            params![auth.episode, submission.as_str(), turn],
            |row| row.get(0),
        )?;
        if resumed {
            adopt_resumed_turn(tx, lead, turn, auth.failed_turn.as_str())?;
        }
    }
    if changed != 0 {
        emit(tx, lead)?;
    }
    Ok(())
}

pub async fn run_due_recoveries(
    store: &Core,
    source: &dyn ReviewListing,
    active_settings: Revision,
) -> Result<(), crate::Error> {
    for candidate in store.due_recovery().await? {
        if candidate.settings != active_settings {
            continue;
        }
        let live = source
            .authenticated_review_head(candidate.identity.clone())
            .await;
        let result = match live {
            Ok(live)
                if live.identity != candidate.identity
                    || live.head_sha != candidate.head
                    || live.state != MergeRequestState::Open =>
            {
                store
                    .defer_recovery(candidate, RecoveryReason::SourceChanged, true)
                    .await
            }
            Ok(live) => match prepare_recovery(store, &candidate).await {
                Ok((authorization, ready)) => {
                    let reserved = store
                        .reserve_recovery(PreparedRecovery {
                            candidate: candidate.clone(),
                            authorization,
                            ready,
                            reviewer: live.authenticated_actor,
                        })
                        .await;
                    match reserved {
                        Err(Error::StaleRevision | Error::Conflict | Error::Busy) => {
                            store
                                .defer_recovery(
                                    candidate,
                                    RecoveryReason::WaitingForLocalEligibility,
                                    false,
                                )
                                .await
                        }
                        result => result,
                    }
                }
                Err(Error::StaleRevision | Error::Conflict) => {
                    store
                        .defer_recovery(candidate, RecoveryReason::TurnChanged, true)
                        .await
                }
                Err(_) => {
                    store
                        .defer_recovery(candidate, RecoveryReason::CapacityUnproved, false)
                        .await
                }
            },
            Err(_) => {
                store
                    .defer_recovery(candidate, RecoveryReason::SourceUnavailable, false)
                    .await
            }
        };
        if let Err(error) = result
            && !matches!(error, Error::StaleRevision | Error::Busy | Error::Conflict)
        {
            return Err(error);
        }
    }
    Ok(())
}

/// The resumption of `candidate` by its lead's agent; `Unavailable` when the agent does not
/// resume a lost session.
async fn prepare_recovery(
    core: &Core,
    candidate: &Candidate,
) -> Result<(RecoveryAuthorization, ReadyWorkflow), Error> {
    core.providers()?
        .agents()
        .get(candidate.lead.binding().identity().provider())?
        .provider
        .recovery()
        .ok_or(Error::Unavailable)?
        .prepare_recovery(candidate)
        .await
}
