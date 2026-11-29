use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::line::SLOTS;
use super::{
    LaunchClaim, LaunchDoor, LaunchLine, LaunchProgress, LaunchReceipt, LaunchRecord,
    LaunchRequest, LaunchStart, LaunchState, LaunchStore, NativeLaunchResult, NativeLauncher,
    ObservedLaunchSettings, QueuedLaunch, Stage,
};
use crate::access::{Actor, AppError, AppFuture};
use crate::events::Snapshot;
use crate::hosts::{HostProof, ObservedInput};
use crate::launch::{Invocation, LaunchInput};
use crate::queue::{MergeRequestState, ReviewSource};
use reviewq_domain::identity::{
    DeliveryId, EventCursor, GitLabOrigin, MergeRequestIid, MrIdentity, ProjectId, ReviewId,
    Revision, SubmissionId,
};
use reviewq_domain::session::{AbsolutePath, HostProvider, LeadTarget};
use reviewq_domain::settings::CheckoutBinding;

/// A store that admits every launch, records how each ended, and keeps its saved line.
#[derive(Default)]
struct Store {
    claims: AtomicUsize,
    queue: Mutex<HashMap<SubmissionId, i64>>,
}

/// The `n`th ID of the form ReviewQ gives attempts and submissions.
fn nth<T: std::str::FromStr<Err: std::fmt::Debug>>(n: usize) -> T {
    format!("00000000-0000-4000-8000-{n:012}").parse().unwrap()
}

impl LaunchStore for Store {
    fn claim_launch(
        &self,
        _: Actor,
        _: LaunchInput,
        _: SubmissionId,
        _: [u8; 32],
    ) -> AppFuture<'_, LaunchClaim> {
        let id = nth(self.claims.fetch_add(1, Ordering::SeqCst));
        Box::pin(async move {
            Ok(LaunchClaim::Admitted {
                id,
                created_at_ms: 0,
            })
        })
    }

    fn finish_launch(
        &self,
        id: DeliveryId,
        state: NativeLaunchResult,
    ) -> AppFuture<'_, Snapshot<LaunchReceipt>> {
        assert!(matches!(state, NativeLaunchResult::Confirmed));
        Box::pin(async move {
            Ok(Snapshot {
                value: LaunchReceipt {
                    id,
                    review: "review".parse().unwrap(),
                    submission: nth(0),
                    state: LaunchState::Confirmed,
                    run: None,
                    session: None,
                    native: None,
                    job: None,
                    claude: None,
                    observed_input: None,
                    provider: HostProvider::Codex,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                },
                cursor: EventCursor::ZERO,
            })
        })
    }

    fn launch_receipt(
        &self,
        _: Actor,
        _: Option<ReviewId>,
        _: SubmissionId,
        _: Option<[u8; 32]>,
    ) -> AppFuture<'_, Option<Snapshot<LaunchReceipt>>> {
        unreachable!()
    }

    fn check_launch(&self, _: Actor, _: DeliveryId) -> AppFuture<'_, ()> {
        unreachable!()
    }

    fn record_claude_locator(
        &self,
        _: Actor,
        _: DeliveryId,
        _: AbsolutePath,
        _: String,
        _: Option<String>,
    ) -> AppFuture<'_, ()> {
        unreachable!()
    }

    fn record_launch_native(
        &self,
        _: Actor,
        _: DeliveryId,
        _: HostProof,
        _: Option<String>,
        _: Option<ObservedLaunchSettings>,
    ) -> AppFuture<'_, ()> {
        unreachable!()
    }

    fn record_launch_input(&self, _: DeliveryId, _: ObservedInput) -> AppFuture<'_, ()> {
        unreachable!()
    }

    fn register_launch(
        &self,
        _: Actor,
        _: DeliveryId,
        _: HostProof,
        _: Option<ObservedLaunchSettings>,
    ) -> AppFuture<'_, LeadTarget> {
        unreachable!()
    }

    fn confirm_claude_launch(
        &self,
        _: Actor,
        _: ReviewId,
        _: SubmissionId,
        _: HostProof,
        _: String,
    ) -> AppFuture<'_, Snapshot<LaunchReceipt>> {
        unreachable!()
    }

    fn withdraw_launch(&self, _: DeliveryId) -> AppFuture<'_, bool> {
        unreachable!()
    }

    fn recover_launches(&self) -> AppFuture<'_, ()> {
        unreachable!()
    }

    fn queue_launch(&self, _: Actor, request: LaunchRequest) -> AppFuture<'_, i64> {
        let mut queue = self.queue.lock().unwrap();
        let since = *queue.entry(request.submission).or_insert(1);
        Box::pin(async move { Ok(since) })
    }

    fn dequeue_launch(&self, _: Actor, submission: SubmissionId) -> AppFuture<'_, ()> {
        self.queue.lock().unwrap().remove(&submission);
        Box::pin(async { Ok(()) })
    }

    fn queued_launches(&self) -> AppFuture<'_, Vec<QueuedLaunch>> {
        unreachable!()
    }

    fn launch_record(
        &self,
        _: Actor,
        _: Option<ReviewId>,
        _: SubmissionId,
    ) -> AppFuture<'_, LaunchRecord> {
        unreachable!()
    }
}

/// A host whose every launch takes `TAKES` and counts how many run at once.
#[derive(Default)]
struct Host {
    running: AtomicUsize,
    most: AtomicUsize,
}

const TAKES: Duration = Duration::from_secs(60);

impl NativeLauncher for Host {
    fn launch(
        &self,
        _: LaunchInput,
        _: LaunchProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = NativeLaunchResult> + Send + '_>> {
        Box::pin(async move {
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(TAKES).await;
            self.running.fetch_sub(1, Ordering::SeqCst);
            NativeLaunchResult::Confirmed
        })
    }
}

/// More launches than slots, started together, each run once a slot frees, however long the
/// ones ahead take, instead of being refused for having waited: with launches that take longer
/// than any call waits for its turn, the last of two slots' worth and one more starts after two
/// rounds. A launch found in the saved line after a restart keeps its time there, a repeat of
/// it joins it and starts nothing, one that ReviewQ was too busy to prepare tries again and
/// runs once, and every launch leaves the saved line once it ended.
#[tokio::test(start_paused = true)]
async fn launches_beyond_the_slots_start_when_one_frees() {
    let store = Arc::new(Store::default());
    let host = Arc::new(Host::default());
    let (_running, stopping) = tokio::sync::watch::channel(false);
    let line = LaunchLine::new(true, stopping);
    let busy_once = Arc::new(AtomicBool::new(true));
    let checkout = AbsolutePath::from_canonical("/checkout".into()).unwrap();
    let source = ReviewSource {
        identity: MrIdentity::new(
            GitLabOrigin::from_canonical("https://gitlab.example.com").unwrap(),
            ProjectId::try_from(1_u64).unwrap(),
            MergeRequestIid::try_from(1_u64).unwrap(),
        ),
        project_path: "group/project".into(),
        title: "Change".into(),
        head_sha: "a".repeat(40).parse().unwrap(),
        state: MergeRequestState::Open,
        updated_at_ms: 0,
        author: None,
        draft: false,
    };
    let input = LaunchInput {
        review: "review".parse().unwrap(),
        prior_source: source.clone(),
        source,
        settings: Revision::try_from(1_u64).unwrap(),
        provider: HostProvider::Codex,
        checkout: CheckoutBinding {
            root: checkout.clone(),
            common_dir: checkout,
        },
        model: None,
        effort: None,
        invocation: Invocation::Custom {
            prompt: "Review it.".into(),
        },
        context: None,
    };
    let enter = async |n: usize| {
        line.enter(
            store.clone(),
            host.clone(),
            Actor::local_operator(),
            LaunchRequest {
                review: input.review.clone(),
                submission: nth(n),
                digest: [0; 32],
                door: LaunchDoor::Dashboard,
                request: "{}".into(),
            },
            {
                let (input, busy_once) = (input.clone(), busy_once.clone());
                move || {
                    let busy = n == 0 && busy_once.swap(false, Ordering::SeqCst);
                    std::future::ready(if busy {
                        Err(AppError::Busy)
                    } else {
                        Ok(input.clone())
                    })
                }
            },
        )
        .await
        .unwrap()
    };
    let started = tokio::time::Instant::now();
    let total = SLOTS * 2 + 1;
    let saved = 7;
    store.queue.lock().unwrap().insert(nth(total - 1), saved);
    let mut launches = Vec::new();
    for n in 0..total {
        launches.push(enter(n).await);
    }
    assert!(launches.iter().take(SLOTS).all(|launch| launch.own()));
    let repeat = enter(total - 1).await;
    assert!(!repeat.own() && matches!(repeat.stage(), Stage::Queued));
    assert_eq!(repeat.since_ms(), saved);
    for launch in launches.into_iter().chain([repeat]) {
        let Ok(LaunchStart::Finished(receipt)) = launch.ended().await else {
            panic!("a launch beyond the slots was refused");
        };
        assert_eq!(receipt.value.state, LaunchState::Confirmed);
    }
    assert_eq!(host.most.load(Ordering::SeqCst), SLOTS);
    assert!(!busy_once.load(Ordering::SeqCst));
    assert_eq!(store.claims.load(Ordering::SeqCst), total);
    assert_eq!(started.elapsed(), TAKES * 3);
    for _ in 0..100 {
        if store.queue.lock().unwrap().is_empty() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("an ended launch stayed in the saved line");
}
