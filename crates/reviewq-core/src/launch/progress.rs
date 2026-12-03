//! Running one launch attempt: the handle the agent reports through while it starts the
//! review, and the recorded end.

use std::sync::Arc;

use reviewq_protocol::ids::DeliveryId;
use reviewq_utils::fs::AbsolutePath;

use super::attempts::{LaunchReceipt, ObservedLaunchSettings};
use super::queue::LaunchStore;
use super::{LaunchInput, NativeLauncher};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::provider::SessionProof;
use crate::retry::until_recorded;
use crate::sessions::ObservedInput;
use crate::sessions::identity::LeadTarget;

/// One durable attempt. The provider checks it at each effect boundary.
#[derive(Clone)]
pub struct LaunchProgress {
    store: Arc<dyn LaunchStore>,
    actor: Actor,
    id: DeliveryId,
    created_at_ms: i64,
}

impl LaunchProgress {
    pub fn id(&self) -> DeliveryId {
        self.id.clone()
    }

    pub fn created_at_ms(&self) -> i64 {
        self.created_at_ms
    }

    pub async fn check(&self) -> Result<(), Error> {
        self.store
            .check_launch(self.actor.clone(), self.id.clone())
            .await
    }

    pub async fn register(
        &self,
        proof: SessionProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> Result<LeadTarget, Error> {
        self.store
            .register_launch(self.actor.clone(), self.id.clone(), proof, settings)
            .await
    }

    pub async fn record_claude_locator(
        &self,
        profile: AbsolutePath,
        name: String,
        job: Option<String>,
    ) -> Result<(), Error> {
        self.store
            .record_claude_locator(self.actor.clone(), self.id.clone(), profile, name, job)
            .await
    }

    pub async fn record_observed_native(
        &self,
        proof: SessionProof,
        job: Option<String>,
    ) -> Result<(), Error> {
        self.store
            .record_launch_native(self.actor.clone(), self.id.clone(), proof, job, None)
            .await
    }

    pub async fn record_observed_input(&self, input: ObservedInput) -> Result<(), Error> {
        self.store.record_launch_input(self.id.clone(), input).await
    }
}

#[derive(Clone, Copy)]
pub enum NativeLaunchResult {
    Confirmed,
    Rejected,
    Uncertain,
    /// Nothing was sent to the host: ReviewQ was busy, or could not reach the host. The
    /// attempt is withdrawn, so the same submission can start it again, and the caller reads
    /// `Busy`, which the line waits out.
    NotStarted,
    /// The review never reached the host: no conversation was made, or the one made never got
    /// the review's first turn. The attempt ends rejected and lets go of any conversation,
    /// which stays registered as a run of the review, and the review can be launched again.
    NeverStarted,
}

/// What the host's own record shows of an attempt whose outcome ReviewQ does not know.
pub enum LaunchReadback<T> {
    /// The review started, as `T` shows.
    Started(T),
    /// The conversation shows the review never started in it.
    NeverStarted,
    /// The host cannot tell now.
    Unknown,
}

/// How a launch in line ended.
#[derive(Clone)]
pub enum LaunchStart {
    /// The submission was saved before; its receipt, as saved.
    Existing(Snapshot<LaunchReceipt>),
    /// A new attempt was admitted and ran to this recorded end.
    Finished(Snapshot<LaunchReceipt>),
}

/// Starts the attempt `id` on `host` and records how it ended. The record is made by
/// `until_recorded`, so neither a caller that stops waiting nor a busy store can leave the
/// attempt pending while the service runs.
pub(super) async fn run_launch(
    store: Arc<dyn LaunchStore>,
    host: Arc<dyn NativeLauncher>,
    actor: Actor,
    id: DeliveryId,
    created_at_ms: i64,
    input: LaunchInput,
) -> Result<Snapshot<LaunchReceipt>, Error> {
    let progress = LaunchProgress {
        store: store.clone(),
        actor,
        id: id.clone(),
        created_at_ms,
    };
    let result = host.launch(input, progress).await;
    let recorded = until_recorded(move || {
        let store = store.clone();
        let id = id.clone();
        async move { record(store.as_ref(), id, result).await }
    });
    recorded.await?.ok_or(Error::Busy)
}

/// Records the host's `result` for the attempt `id`: its receipt, or `None` when the host
/// started nothing and the attempt is withdrawn, so the same submission can start it again.
async fn record(
    store: &dyn LaunchStore,
    id: DeliveryId,
    result: NativeLaunchResult,
) -> Result<Option<Snapshot<LaunchReceipt>>, Error> {
    let result = match result {
        NativeLaunchResult::NotStarted if store.withdraw_launch(id.clone()).await? => {
            return Ok(None);
        }
        // An attempt that holds a native ID may have started after all.
        NativeLaunchResult::NotStarted => NativeLaunchResult::Uncertain,
        result => result,
    };
    store.finish_launch(id, result).await.map(Some)
}
