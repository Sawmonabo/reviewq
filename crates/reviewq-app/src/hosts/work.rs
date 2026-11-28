use std::sync::Arc;
use std::time::Duration;

use reviewq_domain::identity::{GitSha, NativeSessionId, RunId, SessionKey, SubmissionId};
use tokio::time::Instant;

use crate::access::{Actor, AppError};
use crate::events::Snapshot;
use crate::record::until_recorded;
use crate::settings::RuntimeSources;
use crate::workflow::{WorkflowBinding, WorkflowRequirement};

use super::{
    DeliveryClaim, DeliveryReceipt, DeliveryWork, LeadStore, MessageBody, NativeHost,
    RecoverableDelivery, SubmitMessage,
};

/// How long one delivery attempt may take, from its claim to its recorded outcome. The
/// service cuts `recover_delivery` at this time. Within it the host must return its
/// observation by `DispatchGuard::deadline`, which leaves `FINISH_RESERVE` for recording it;
/// the host chooses how much of that it needs after the native submit. The record itself is
/// made by `until_recorded`, which the cut does not stop, so the claim's lease (`CLAIM_MS` in
/// the store) must outlast this limit and the store's own wait for room, `wait::LONGEST`.
pub const DELIVERY_LIMIT: Duration = Duration::from_secs(60);
/// The part of `DELIVERY_LIMIT` kept for recording the outcome after the host returns.
const FINISH_RESERVE: Duration = Duration::from_secs(10);

/// The dispatch adapter must call this after preparing the exact native request.
pub struct DispatchGuard {
    store: Arc<dyn LeadStore>,
    claim: DeliveryClaim,
    workflow_confirmed: bool,
    sources: Arc<RuntimeSources>,
    deadline: Instant,
}

/// Checks a saved lead's existing follow-up claim before loading it.
pub struct FollowupResume {
    store: Arc<dyn LeadStore>,
    claim: DeliveryClaim,
}

impl FollowupResume {
    pub fn thread(&self) -> &NativeSessionId {
        self.claim.target.binding().identity().native_id()
    }

    pub async fn check(self, pending_threads: Vec<NativeSessionId>) -> Result<(), AppError> {
        self.store
            .authorize_followup_dispatch(self.claim, pending_threads)
            .await
    }
}

impl DispatchGuard {
    /// When the host must have returned its observation of this delivery attempt.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn async_question(&self) -> Option<&super::AsyncQuestionDispatch> {
        match &self.claim.work {
            DeliveryWork::Dispatch { async_question, .. } => async_question.as_deref(),
            DeliveryWork::Reconcile { .. } => None,
        }
    }

    pub fn workflow(&self) -> Option<&crate::workflow::WorkflowGuard> {
        match &self.claim.work {
            DeliveryWork::Dispatch { workflow, .. } => workflow.as_deref(),
            DeliveryWork::Reconcile { .. } => None,
        }
    }

    pub fn is_followup(&self) -> bool {
        self.workflow()
            .is_some_and(|workflow| matches!(workflow.binding, WorkflowBinding::Followup(_)))
    }

    pub fn followup_resume(&self) -> Result<FollowupResume, AppError> {
        if !self.is_followup() {
            return Err(AppError::Forbidden);
        }
        Ok(FollowupResume {
            store: self.store.clone(),
            claim: self.claim.clone(),
        })
    }

    pub async fn workflow_requirements(
        &self,
    ) -> Result<crate::workflow::WorkflowRequirements, AppError> {
        self.store.workflow_requirements(&self.claim).await
    }

    /// Uses the current credential generation to observe the actual remote workflow requirements.
    pub async fn verify_workflow_source(&self) -> Result<GitSha, AppError> {
        let guard = self.workflow().ok_or(AppError::InvalidRequest)?;
        let views = self.sources.current().await?;
        if views.revision != guard.settings || !views.collection_enabled {
            return Err(AppError::StaleRevision);
        }
        let reader = views.reader.ok_or(AppError::Unavailable)?;
        let requirements = self.workflow_requirements().await?;
        if matches!(requirements.requirement, WorkflowRequirement::Recovery) {
            let live = reader
                .authenticated_review_head(requirements.identity.clone())
                .await?;
            requirements.check_review(
                &live.identity,
                &live.head_sha,
                live.state,
                live.authenticated_actor,
                &guard.head,
            )?;
            return Ok(live.head_sha);
        }
        let snapshot = reader
            .workflow_snapshot(requirements.identity.clone())
            .await?;
        requirements.check(&snapshot, &guard.head)?;
        Ok(snapshot.review.head_sha)
    }

    /// Records successful revalidation by the adapter immediately before automatic delivery.
    pub fn confirm_workflow(
        mut self,
        settings: &crate::workflow::ReadyWorkflow,
        head: &reviewq_domain::identity::GitSha,
    ) -> Result<Self, AppError> {
        let guard = self.workflow().ok_or(AppError::InvalidRequest)?;
        if &guard.ready != settings || &guard.head != head {
            return Err(AppError::StaleRevision);
        }
        self.workflow_confirmed = true;
        Ok(self)
    }

    pub async fn check(self, pending_threads: Vec<NativeSessionId>) -> Result<(), AppError> {
        if self.workflow().is_some() && !self.workflow_confirmed {
            return Err(AppError::Forbidden);
        }
        if self.is_followup() {
            self.store
                .authorize_followup_dispatch(self.claim, pending_threads)
                .await
        } else {
            self.store.authorize_dispatch(self.claim).await
        }
    }
}

pub async fn send_message(
    store: &(impl LeadStore + ?Sized),
    actor: Actor,
    run: RunId,
    session: SessionKey,
    submission: SubmissionId,
    message: MessageBody,
) -> Result<Snapshot<DeliveryReceipt>, AppError> {
    let target = store.lookup_lead(actor.clone(), run, session).await?.value;
    store
        .admit_message(
            actor,
            SubmitMessage::user_input(target, submission, message, None),
        )
        .await
}

pub async fn recover_delivery(
    store: Arc<dyn LeadStore>,
    host: &dyn NativeHost,
    candidate: RecoverableDelivery,
    sources: Arc<RuntimeSources>,
) -> Result<(), AppError> {
    let deadline = Instant::now() + DELIVERY_LIMIT - FINISH_RESERVE;
    let Some(claim) = store
        .claim_delivery(candidate.cursor.delivery_id, candidate.state)
        .await?
    else {
        return Ok(());
    };
    let result = match &claim.work {
        DeliveryWork::Dispatch {
            text, report_ref, ..
        } => {
            host.dispatch(
                claim.target.clone(),
                claim.delivery_id.clone(),
                text.clone(),
                report_ref.clone(),
                DispatchGuard {
                    store: store.clone(),
                    claim: claim.clone(),
                    workflow_confirmed: false,
                    sources,
                    deadline,
                },
            )
            .await
        }
        DeliveryWork::Reconcile {
            cursor,
            latest_only,
        } => {
            host.observe(
                claim.target.clone(),
                claim.delivery_id.clone(),
                cursor.clone(),
                claim.purpose.requires_new_turn(),
                *latest_only,
            )
            .await
        }
    };
    // The outcome is known now: it is recorded beside the service's cut of this attempt, so a
    // `NotSubmitted` that waits for the store still returns the delivery to the queue.
    until_recorded(move || {
        let store = store.clone();
        let (claim, result) = (claim.clone(), result.clone());
        async move { store.finish_delivery(claim, result).await }
    })
    .await?;
    Ok(())
}

pub async fn receipt(
    store: &(impl LeadStore + ?Sized),
    actor: Actor,
    run: RunId,
    session: SessionKey,
    submission: SubmissionId,
) -> Result<Snapshot<DeliveryReceipt>, AppError> {
    let lead = store.lookup_lead(actor.clone(), run, session).await?.value;
    store
        .read_receipt(actor, lead.target().clone(), submission)
        .await
}
