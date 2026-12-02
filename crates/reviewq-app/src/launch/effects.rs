use std::sync::Arc;

use reviewq_domain::identity::{
    DeliveryId, NativeSessionId, ReviewId, RunId, SessionKey, SubmissionId,
};
use reviewq_domain::session::{HostProvider, LeadTarget};
use reviewq_utils::fs::AbsolutePath;

use crate::access::{Actor, AppError, AppFuture};
use crate::events::Snapshot;
use crate::hosts::{HostProof, ObservedInput};
use crate::record::until_recorded;

use super::LaunchInput;

mod line;
pub use line::{Blocked, Cause, Entered, InLine, LaunchLine, Stage, passing};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchState {
    Pending,
    Confirmed,
    Rejected,
    Uncertain,
}

#[derive(Clone)]
pub struct LaunchReceipt {
    pub id: DeliveryId,
    pub review: ReviewId,
    pub submission: SubmissionId,
    pub state: LaunchState,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub native: Option<NativeSessionId>,
    pub job: Option<String>,
    pub claude: Option<ClaudeLaunchLocator>,
    pub observed_input: Option<ObservedInput>,
    pub provider: HostProvider,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Private launch correlation recorded before starting the native job.
#[derive(Clone)]
pub struct ClaudeLaunchLocator {
    pub profile: AbsolutePath,
    pub checkout: AbsolutePath,
    pub name: Option<String>,
    pub native: Option<NativeSessionId>,
    pub job: Option<String>,
}

pub enum LaunchClaim {
    Existing(Box<Snapshot<LaunchReceipt>>),
    Admitted { id: DeliveryId, created_at_ms: i64 },
}

/// The door a launch came in by, so one saved in line is rebuilt as a request of that door,
/// by the actor that door admits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchDoor {
    /// The dashboard's start, by the local operator.
    Dashboard,
    /// The `start_review` tool, by the agent actor.
    Agent,
}

/// A launch as the line saves it before it waits: `request` holds the canonical bytes of the
/// door's request, whose SHA-256 is `digest`.
#[derive(Clone)]
pub struct LaunchRequest {
    pub review: ReviewId,
    pub submission: SubmissionId,
    pub digest: [u8; 32],
    pub door: LaunchDoor,
    pub request: String,
}

/// A launch saved in line, as startup finds it.
pub struct QueuedLaunch {
    pub actor: Actor,
    pub request: LaunchRequest,
}

/// What the store holds of a submission: its attempt, or else its place in line.
pub enum LaunchRecord {
    Saved(Box<Snapshot<LaunchReceipt>>),
    /// In line since then, in Unix milliseconds, and not claimed yet.
    Queued(i64),
    Unknown,
}

/// What cancelling a launch saved in line found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuedCancel {
    Cancelled,
    /// Its attempt is saved: it may have started.
    Claimed,
    /// Not in the saved line, or cancelled already.
    Missing,
}

pub struct ObservedLaunchSettings {
    pub model: String,
    pub effort: Option<String>,
}

pub trait LaunchStore: Send + Sync {
    fn launch_receipt(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
        digest: Option<[u8; 32]>,
    ) -> AppFuture<'_, Option<Snapshot<LaunchReceipt>>>;

    fn claim_launch(
        &self,
        actor: Actor,
        input: LaunchInput,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> AppFuture<'_, LaunchClaim>;

    fn check_launch(&self, actor: Actor, id: DeliveryId) -> AppFuture<'_, ()>;

    /// Saves the private locator of the pending Claude attempt `id`. Without `job`, the save
    /// made just before the spawn, it also checks the attempt as `check_launch` does, in the
    /// same transaction, so the spawn that follows never rests on an older check.
    fn record_claude_locator(
        &self,
        actor: Actor,
        id: DeliveryId,
        profile: AbsolutePath,
        name: String,
        job: Option<String>,
    ) -> AppFuture<'_, ()>;

    fn record_launch_native(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: HostProof,
        job: Option<String>,
        settings: Option<ObservedLaunchSettings>,
    ) -> AppFuture<'_, ()>;

    fn record_launch_input(&self, id: DeliveryId, input: ObservedInput) -> AppFuture<'_, ()>;

    fn register_launch(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: HostProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> AppFuture<'_, LeadTarget>;

    fn confirm_claude_launch(
        &self,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
        proof: HostProof,
        job: String,
    ) -> AppFuture<'_, Snapshot<LaunchReceipt>>;

    fn finish_launch(
        &self,
        id: DeliveryId,
        state: NativeLaunchResult,
    ) -> AppFuture<'_, Snapshot<LaunchReceipt>>;

    /// Removes a pending attempt the host never started, which holds no native ID, so the
    /// same submission can be admitted again: false, leaving it as it is, for any other.
    fn withdraw_launch(&self, id: DeliveryId) -> AppFuture<'_, bool>;

    /// Makes every launch that cannot have outlived the process startable again. A launch
    /// still saved in line whose attempt never reached the host loses the attempt and stays
    /// in line, to be entered again; one whose attempt may have started leaves the line.
    fn recover_launches(&self) -> AppFuture<'_, ()>;

    /// Saves `request` of `actor` in line and returns when it entered, in Unix milliseconds:
    /// the time it was saved before when the same request is in line already, and
    /// `Conflict` when another request of that submission, or of another review, is.
    fn queue_launch(&self, actor: Actor, request: LaunchRequest) -> AppFuture<'_, i64>;

    /// Cancels the launch `submission` of `actor` saved in line, unless it was claimed: it
    /// keeps its saved row, marked cancelled, so it is no longer listed in the saved line, a
    /// claim of it is refused, and so is a later save of the same submission, until the row
    /// is pruned two days after the launch entered the line.
    fn cancel_queued_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> AppFuture<'_, QueuedCancel>;

    /// Takes the launch `submission` of `actor` out of the saved line, once it ended. A
    /// cancelled one keeps its row.
    fn dequeue_launch(&self, actor: Actor, submission: SubmissionId) -> AppFuture<'_, ()>;

    /// Every launch saved in line, in the order they entered it.
    fn queued_launches(&self) -> AppFuture<'_, Vec<QueuedLaunch>>;

    /// The attempt saved for `submission` of `actor`, for `review` when given, or else its
    /// place in the saved line, both read at one moment.
    fn launch_record(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
    ) -> AppFuture<'_, LaunchRecord>;
}

pub trait NativeLauncher: Send + Sync {
    fn launch(
        &self,
        input: LaunchInput,
        progress: LaunchProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = NativeLaunchResult> + Send + '_>>;

    /// What the conversation `target` shows of the launch attempt `id`.
    fn reconcile(
        &self,
        _target: LeadTarget,
        _id: DeliveryId,
    ) -> AppFuture<'_, LaunchReadback<ObservedInput>> {
        Box::pin(async { Ok(LaunchReadback::Unknown) })
    }

    fn reconcile_job(
        &self,
        _locator: ClaudeLaunchLocator,
        _created_at_ms: i64,
    ) -> AppFuture<'_, Option<(HostProof, String)>> {
        Box::pin(async { Ok(None) })
    }
}

#[derive(Default)]
pub struct NativeLaunchers {
    pub codex: Option<Arc<dyn NativeLauncher>>,
    pub claude: Option<Arc<dyn NativeLauncher>>,
}

impl NativeLaunchers {
    /// The launcher of `provider`: `PreconditionFailed` when this installation has none set
    /// up, which no retry changes.
    pub fn select(&self, provider: HostProvider) -> Result<Arc<dyn NativeLauncher>, AppError> {
        match provider {
            HostProvider::Codex => self.codex.clone(),
            HostProvider::Claude => self.claude.clone(),
        }
        .ok_or(AppError::PreconditionFailed)
    }
}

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

    pub async fn check(&self) -> Result<(), AppError> {
        self.store
            .check_launch(self.actor.clone(), self.id.clone())
            .await
    }

    pub async fn register(
        &self,
        proof: HostProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> Result<LeadTarget, AppError> {
        self.store
            .register_launch(self.actor.clone(), self.id.clone(), proof, settings)
            .await
    }

    pub async fn record_claude_locator(
        &self,
        profile: AbsolutePath,
        name: String,
        job: Option<String>,
    ) -> Result<(), AppError> {
        self.store
            .record_claude_locator(self.actor.clone(), self.id.clone(), profile, name, job)
            .await
    }

    pub async fn record_observed_native(
        &self,
        proof: HostProof,
        job: Option<String>,
    ) -> Result<(), AppError> {
        self.store
            .record_launch_native(self.actor.clone(), self.id.clone(), proof, job, None)
            .await
    }

    pub async fn record_observed_input(&self, input: ObservedInput) -> Result<(), AppError> {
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
async fn run_launch(
    store: Arc<dyn LaunchStore>,
    host: Arc<dyn NativeLauncher>,
    actor: Actor,
    id: DeliveryId,
    created_at_ms: i64,
    input: LaunchInput,
) -> Result<Snapshot<LaunchReceipt>, AppError> {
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
    recorded.await?.ok_or(AppError::Busy)
}

/// Records the host's `result` for the attempt `id`: its receipt, or `None` when the host
/// started nothing and the attempt is withdrawn, so the same submission can start it again.
async fn record(
    store: &dyn LaunchStore,
    id: DeliveryId,
    result: NativeLaunchResult,
) -> Result<Option<Snapshot<LaunchReceipt>>, AppError> {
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

#[cfg(test)]
mod tests;
