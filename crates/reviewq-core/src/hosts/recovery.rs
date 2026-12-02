//! Opt-in continuation and exact managed interrupt authority.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{GitSha, ReportHash, RunId, SessionKey, TurnId};
use reviewq_protocol::labelled;

use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::hosts::identity::LeadTarget;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::workflow::{NativeWorkflowProof, ReadyWorkflow};

labelled!(RecoveryKind { UsageLimit=>"usage_limit",ModelCapacity=>"model_capacity",Access=>"access" });
labelled!(RecoveryState {
    Disabled=>"disabled", Waiting=>"waiting", Queued=>"queued", Started=>"started",
    Uncertain=>"uncertain", Cancelled=>"cancelled", Complete=>"complete",
});
labelled!(InterruptState { Reserved=>"reserved", Interrupted=>"interrupted", Deferred=>"deferred", Rejected=>"rejected", Uncertain=>"uncertain" });

pub struct Preferences {
    pub revision: Revision,
    pub automatic: bool,
}
#[derive(Clone)]
pub struct Episode {
    pub id: String,
    pub revision: Revision,
    pub turn: TurnId,
    pub kind: RecoveryKind,
    pub state: RecoveryState,
    pub reason: Option<String>,
    pub due_at_ms: Option<i64>,
}
#[derive(Clone)]
pub struct Candidate {
    pub episode: Episode,
    pub lead: LeadTarget,
    pub identity: crate::providers::git_hosting::MrIdentity,
    pub head: GitSha,
    pub settings: Revision,
    pub account: Option<ReportHash>,
    pub model_provider: Option<String>,
    pub prior_capacity: Option<ReportHash>,
}
pub struct NativeFailure {
    pub turn: TurnId,
    pub kind: RecoveryKind,
    pub account: Option<ReportHash>,
    pub model_provider: Option<String>,
    pub at_ms: Option<i64>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryAuthorization {
    pub episode: String,
    pub failed_turn: TurnId,
    pub root_turn: TurnId,
    pub kind: RecoveryKind,
    pub account: ReportHash,
    pub capacity: ReportHash,
    pub model_provider: String,
}
pub struct PreparedRecovery {
    pub candidate: Candidate,
    pub authorization: RecoveryAuthorization,
    pub ready: ReadyWorkflow,
    pub reviewer: u64,
}

pub enum ManagedInterruptTarget {
    Codex(LeadTarget),
    Claude(TurnId),
}

#[derive(Clone)]
pub struct InterruptClaim {
    pub target: LeadTarget,
    pub claude_job: Option<String>,
    pub turn: TurnId,
    pub state: InterruptState,
    pub acquired: bool,
    pub cursor: EventCursor,
}

pub struct InterruptGuard {
    store: Arc<dyn RecoveryStore>,
    claim: InterruptClaim,
}

impl InterruptGuard {
    pub fn new(store: Arc<dyn RecoveryStore>, claim: InterruptClaim) -> Self {
        Self { store, claim }
    }

    pub fn claim(&self) -> &InterruptClaim {
        &self.claim
    }

    pub async fn check(&self) -> Result<(), crate::Error> {
        self.store.check_interrupt(self.claim.clone()).await
    }
}

pub trait NativeJobInterrupt: Send + Sync {
    fn interrupt_job(&self, guard: InterruptGuard) -> BoxFuture<'_, Result<InterruptState, Error>>;
    fn observe_stopped_job(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<bool, Error>>;
}

pub trait RecoveryStore: Send + Sync {
    fn recovery_preferences(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<Preferences>, Error>>;
    fn save_recovery_preferences(
        &self,
        actor: Actor,
        expected: Revision,
        automatic: bool,
    ) -> BoxFuture<'_, Result<Snapshot<Preferences>, Error>>;
    fn recovery_state(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<Option<Episode>>, Error>>;
    fn cancel_recovery(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        episode_id: String,
        expected: Revision,
    ) -> BoxFuture<'_, Result<Snapshot<Episode>, Error>>;
    fn due_recovery(&self) -> BoxFuture<'_, Result<Vec<Candidate>, Error>>;
    fn defer_recovery(
        &self,
        candidate: Candidate,
        reason: &'static str,
        cancel: bool,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn reserve_recovery(&self, input: PreparedRecovery) -> BoxFuture<'_, Result<(), Error>>;
    fn interrupt_target(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<Option<ManagedInterruptTarget>>, Error>>;
    fn claim_interrupt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        turn: TurnId,
    ) -> BoxFuture<'_, Result<InterruptClaim, Error>>;
    fn check_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<(), Error>>;
    fn finish_interrupt(
        &self,
        claim: InterruptClaim,
        state: InterruptState,
    ) -> BoxFuture<'_, Result<Snapshot<InterruptState>, Error>>;
}

pub async fn run_due_recoveries(
    store: &dyn RecoveryStore,
    source: &dyn ReviewListing,
    native: &dyn NativeWorkflowProof,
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
                    .defer_recovery(candidate, "recovery_source_changed", true)
                    .await
            }
            Ok(live) => match native.prepare_recovery(&candidate).await {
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
                                    "recovery_waiting_for_local_eligibility",
                                    false,
                                )
                                .await
                        }
                        result => result,
                    }
                }
                Err(Error::StaleRevision | Error::Conflict) => {
                    store
                        .defer_recovery(candidate, "recovery_native_turn_changed", true)
                        .await
                }
                Err(_) => {
                    store
                        .defer_recovery(candidate, "recovery_native_capacity_unproved", false)
                        .await
                }
            },
            Err(_) => {
                store
                    .defer_recovery(candidate, "recovery_source_unavailable", false)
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
