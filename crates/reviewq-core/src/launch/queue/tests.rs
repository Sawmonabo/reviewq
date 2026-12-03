use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::provider::{IdForm, MergeRequestIid, ProjectId};
use reviewq_protocol::ids::{DeliveryId, ReviewId, SubmissionId};
use reviewq_protocol::tools::ToolNames;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::params;

use super::pending::{LaunchRecord, LaunchRequest, LaunchRequester, QueuedCancel, QueuedLaunch};
use super::{Blocked, LaunchQueue, LaunchQueueState, LaunchStore, SLOTS, WaitCause};
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::launch::attempts::{LaunchClaim, LaunchLocator, LaunchReceipt, ObservedLaunchSettings};
use crate::launch::progress::{LaunchOutcome, LaunchProgress, LaunchStart};
use crate::launch::{Invocation, LaunchCheck, LaunchCheckResult, LaunchInput};
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{
    AgentInterrupts, AgentLauncher, AgentProvider, AgentQuestions, AgentSessions, Model,
    SessionProof, SkillOption,
};
use crate::providers::agents::routes::Route;
use crate::providers::agents::transcript::TranscriptFormat;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::providers::git_hosting::{GitHostingOrigin, MrIdentity};
use crate::reports::reminder::Rules;
use crate::sessions::ObservedInput;
use crate::settings::workspace::CheckoutBinding;
use crate::{Core, Error};

const IN_LINE: &str = "00000000-0000-4000-8000-000000000001";
const STARTED: &str = "00000000-0000-4000-8000-000000000002";

const TAKES: Duration = Duration::from_secs(60);

/// A store that admits every launch, records how each ended, and keeps its saved line.
#[derive(Default)]
struct Store {
    claims: AtomicUsize,
    queue: Mutex<HashMap<SubmissionId, i64>>,
    cancelled: Mutex<HashSet<SubmissionId>>,
}

impl LaunchStore for Store {
    fn claim_launch(
        &self,
        _: Actor,
        _: LaunchInput,
        submission: SubmissionId,
        _: [u8; 32],
    ) -> BoxFuture<'_, Result<LaunchClaim, Error>> {
        if self.cancelled.lock().unwrap().contains(&submission) {
            return Box::pin(async { Err(Error::Conflict) });
        }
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
        state: LaunchOutcome,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        assert!(matches!(state, LaunchOutcome::Confirmed));
        Box::pin(async move {
            Ok(Snapshot {
                value: LaunchReceipt {
                    id,
                    review: "review".parse().unwrap(),
                    submission: nth(0),
                    state: LaunchState::Confirmed,
                    run: None,
                    session: None,
                    agent_session_id: None,
                    job: None,
                    locator: None,
                    agent_home: None,
                    checkout: None,
                    observed_input: None,
                    provider: "agent".parse().unwrap(),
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
    ) -> BoxFuture<'_, Result<Option<Snapshot<LaunchReceipt>>, Error>> {
        unreachable!()
    }

    fn check_launch(&self, _: Actor, _: DeliveryId) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }

    fn record_locator(
        &self,
        _: Actor,
        _: DeliveryId,
        _: LaunchLocator,
    ) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }

    fn record_launch_session(
        &self,
        _: Actor,
        _: DeliveryId,
        _: SessionProof,
        _: Option<String>,
        _: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }

    fn record_launch_input(
        &self,
        _: DeliveryId,
        _: ObservedInput,
    ) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }

    fn register_launch(
        &self,
        _: Actor,
        _: DeliveryId,
        _: SessionProof,
        _: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<LeadTarget, Error>> {
        unreachable!()
    }

    fn confirm_job_launch(
        &self,
        _: Actor,
        _: ReviewId,
        _: SubmissionId,
        _: SessionProof,
        _: String,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        unreachable!()
    }

    fn withdraw_launch(&self, _: DeliveryId) -> BoxFuture<'_, Result<bool, Error>> {
        unreachable!()
    }

    fn recover_launches(&self) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }

    fn queue_launch(&self, _: Actor, request: LaunchRequest) -> BoxFuture<'_, Result<i64, Error>> {
        if self.cancelled.lock().unwrap().contains(&request.submission) {
            return Box::pin(async { Err(Error::Conflict) });
        }
        let mut queue = self.queue.lock().unwrap();
        let since = *queue.entry(request.submission).or_insert_with(now_ms);
        Box::pin(async move { Ok(since) })
    }

    fn cancel_queued_launch(
        &self,
        _: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<QueuedCancel, Error>> {
        let found = self.queue.lock().unwrap().remove(&submission).is_some();
        if found {
            self.cancelled.lock().unwrap().insert(submission);
        }
        let outcome = if found {
            QueuedCancel::Cancelled
        } else {
            QueuedCancel::Missing
        };
        Box::pin(async move { Ok(outcome) })
    }

    fn dequeue_launch(
        &self,
        _: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<(), Error>> {
        self.queue.lock().unwrap().remove(&submission);
        Box::pin(async { Ok(()) })
    }

    fn queued_launches(&self) -> BoxFuture<'_, Result<Vec<QueuedLaunch>, Error>> {
        unreachable!()
    }

    fn launch_record(
        &self,
        _: Actor,
        _: Option<ReviewId>,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<LaunchRecord, Error>> {
        let since = self.queue.lock().unwrap().get(&submission).copied();
        Box::pin(async move { Ok(since.map_or(LaunchRecord::Unknown, LaunchRecord::Queued)) })
    }
}

/// An agent whose every launch takes `TAKES` and counts how many run at once.
#[derive(Default)]
struct Host {
    running: AtomicUsize,
    most: AtomicUsize,
}

impl AgentLauncher for Host {
    fn models(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>, Error>> {
        unreachable!()
    }

    fn skills(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        unreachable!()
    }

    fn skill_prompt(&self, _: &str, _: Option<&str>) -> String {
        unreachable!()
    }

    fn check_launch(&self, _: LaunchCheck) -> BoxFuture<'_, Result<LaunchCheckResult, Error>> {
        unreachable!()
    }

    fn launch(&self, _: LaunchInput, _: LaunchProgress) -> BoxFuture<'_, LaunchOutcome> {
        Box::pin(async move {
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(TAKES).await;
            self.running.fetch_sub(1, Ordering::SeqCst);
            LaunchOutcome::Confirmed
        })
    }
}

impl AgentProvider for Host {
    fn descriptor(&self) -> &'static AgentDescriptor {
        unreachable!()
    }

    fn present(&self) -> bool {
        true
    }

    fn has_program(&self) -> bool {
        true
    }

    fn sessions(&self) -> &dyn AgentSessions {
        unreachable!()
    }

    fn launcher(&self) -> &dyn AgentLauncher {
        self
    }

    fn questions(&self) -> &dyn AgentQuestions {
        unreachable!()
    }

    fn interrupts(&self) -> &dyn AgentInterrupts {
        unreachable!()
    }

    fn transcript(&self) -> &'static dyn TranscriptFormat {
        unreachable!()
    }

    fn routes(&self) -> Vec<Route> {
        Vec::new()
    }
}

/// The time now in Unix milliseconds, as the store saves when a launch entered the line.
fn now_ms() -> i64 {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

/// The `n`th ID of the form ReviewQ gives attempts and submissions.
fn nth<T: std::str::FromStr<Err: std::fmt::Debug>>(n: usize) -> T {
    format!("00000000-0000-4000-8000-{n:012}").parse().unwrap()
}

/// More launches than slots, started together, each run once a slot frees, however long the
/// ones ahead take, instead of being refused for having waited: with launches that take longer
/// than any call waits for its turn, the last of two slots' worth and one more starts after two
/// rounds. A launch found in the saved line after a restart keeps its time there, a repeat of
/// it joins it and starts nothing, and every launch leaves the saved line once it ended.
#[tokio::test(start_paused = true)]
async fn launches_beyond_the_slots_start_when_one_frees() {
    let store = Arc::new(Store::default());
    let host = Arc::new(Host::default());
    let (_running, stopping) = tokio::sync::watch::channel(false);
    let line = LaunchQueue::new(true, stopping);
    let input = input();
    let enter = async |n: usize| {
        let input = input.clone();
        line.enter(
            store.clone(),
            host.clone(),
            "agent".parse().unwrap(),
            Actor::local_operator(),
            request(&input, n),
            move || std::future::ready(Ok(input.clone())),
        )
        .await
        .unwrap()
    };
    let started = tokio::time::Instant::now();
    let total = SLOTS * 2 + 1;
    // Saved an hour ago, well within the day a launch may wait.
    let saved = now_ms() - 3_600_000;
    store.queue.lock().unwrap().insert(nth(total - 1), saved);
    let mut launches = Vec::new();
    for n in 0..total {
        launches.push(enter(n).await);
    }
    assert!(launches.iter().take(SLOTS).all(|launch| launch.own()));
    let repeat = enter(total - 1).await;
    assert!(!repeat.own() && matches!(repeat.stage(), LaunchQueueState::Queued(None)));
    assert_eq!(repeat.since_ms(), saved);
    for launch in launches.into_iter().chain([repeat]) {
        let Ok(LaunchStart::Finished(receipt)) = launch.ended().await else {
            panic!("a launch beyond the slots was refused");
        };
        assert_eq!(receipt.value.state, LaunchState::Confirmed);
    }
    assert_eq!(host.most.load(Ordering::SeqCst), SLOTS);
    assert_eq!(store.claims.load(Ordering::SeqCst), total);
    assert_eq!(started.elapsed(), TAKES * 3);
    assert!(
        left_line(&store).await,
        "an ended launch stayed in the saved line"
    );
}

/// Many launches of one host waiting out one Git host outage cost one try per wait, the wait
/// doubling, and all run once each when it clears. One withdrawn while it waits never runs,
/// leaves the saved line, and a later start of the same submission is refused. Then one
/// launch that keeps failing by itself, as for its own merge request, holds each other launch
/// of its host back for at most one short wait, and backs off on its own.
#[tokio::test(start_paused = true)]
async fn an_outage_costs_one_try_per_wait() {
    let store = Arc::new(Store::default());
    let host = Arc::new(Host::default());
    let (_running, stopping) = tokio::sync::watch::channel(false);
    let line = LaunchQueue::new(true, stopping);
    let (outage, tries) = (
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicUsize::new(0)),
    );
    let input = input();
    let total = SLOTS + 4;
    // The launch that keeps failing by itself, and how often it tried.
    let (stubborn, stubborn_tries) = (total + 1, Arc::new(AtomicUsize::new(0)));
    let enter = async |n: usize| {
        let (input, outage, tries) = (input.clone(), outage.clone(), tries.clone());
        let lone = stubborn_tries.clone();
        line.enter(
            store.clone(),
            host.clone(),
            "agent".parse().unwrap(),
            Actor::local_operator(),
            request(&input, n),
            move || {
                tries.fetch_add(1, Ordering::SeqCst);
                if n == stubborn {
                    lone.fetch_add(1, Ordering::SeqCst);
                }
                std::future::ready(if outage.load(Ordering::SeqCst) || n == stubborn {
                    Err(Blocked {
                        error: Error::Unavailable,
                        on: WaitCause::Provider("git-host".parse().unwrap()),
                    })
                } else {
                    Ok(input.clone())
                })
            },
        )
        .await
    };
    let mut launches = Vec::new();
    for n in 0..total {
        launches.push(enter(n).await.unwrap());
    }
    let pause = |seconds: u64| tokio::time::sleep(Duration::from_millis(seconds * 1000 + 500));
    pause(1).await;
    let burst = tries.load(Ordering::SeqCst);
    assert!((1..=SLOTS).contains(&burst));
    let withdrawn = enter(total).await.unwrap();
    assert!(matches!(
        withdrawn.stage(),
        LaunchQueueState::Queued(Some(WaitCause::Provider(ref host))) if host.as_str() == "git-host"
    ));
    let (actor, review, last) = (Actor::local_operator(), input.review.clone(), nth(total));
    line.withdraw(store.as_ref(), &actor, &review, &last)
        .await
        .unwrap();
    let again = line.withdraw(store.as_ref(), &actor, &review, &last);
    assert!(matches!(again.await, Err(Error::NotFound)));
    assert!(matches!(enter(total).await, Err(Error::Conflict)));
    // The probes at 2 s and 6 s fail; the one at 14 s gets going.
    for (wait, tried) in [(1, 1), (4, 2)] {
        pause(wait).await;
        assert_eq!(tries.load(Ordering::SeqCst), burst + tried);
    }
    outage.store(false, Ordering::SeqCst);
    for launch in launches {
        let Ok(LaunchStart::Finished(receipt)) = launch.ended().await else {
            panic!("a launch that waited out the outage was refused");
        };
        assert_eq!(receipt.value.state, LaunchState::Confirmed);
    }
    assert_eq!(tries.load(Ordering::SeqCst), burst + 2 + total);
    assert_eq!(store.claims.load(Ordering::SeqCst), total);
    assert!(matches!(withdrawn.stage(), LaunchQueueState::Withdrawn));
    assert!(left_line(&store).await, "a launch stayed in the saved line");

    let claims = || store.claims.load(Ordering::SeqCst);
    enter(stubborn).await.unwrap();
    let mut healthy = Vec::new();
    for n in stubborn + 1..stubborn + 7 {
        pause(9).await;
        let before = claims();
        healthy.push(enter(n).await.unwrap());
        pause(2).await;
        assert_eq!(
            claims(),
            before + 1,
            "a launch waited on another's own failure"
        );
    }
    // About 72 s in, its tries at 0, 2, 6, 14, 30 and 62 s.
    assert!((2..=7).contains(&stubborn_tries.load(Ordering::SeqCst)));
    line.withdraw(store.as_ref(), &actor, &review, &nth(stubborn))
        .await
        .unwrap();
    for launch in healthy {
        assert!(matches!(launch.ended().await, Ok(LaunchStart::Finished(_))));
    }
}

/// A launch saved in line survives a restart: its attempt that never reached the host is
/// withdrawn and it stays in line, to be entered once more, while one whose attempt may have
/// started leaves the line and reads as uncertain. A repeat of the same request keeps its
/// time in line, and another request under the same submission is a conflict. A launch
/// cancelled while it waits stays refused after a restart, and its end does not lift that.
#[test]
fn a_saved_line_survives_a_restart() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let temp = tempfile::tempdir().unwrap();
            std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = AbsolutePath::from_canonical(temp.path().join("q.sqlite3")).unwrap();
            let store = Core::open(crate::Options {
                database: path,
                cursor_key: [0; 32],
                sends_allowed: false,
                validation: false,
                stopping: tokio::sync::watch::channel(false).1,
                agents: &[],
            }).await.unwrap();
            let operator = Actor::local_operator();
            let key = operator.key();
            store
                .store()
                .write(move |tx| {
                    tx.execute_batch(
                        "INSERT INTO settings_projects VALUES('https://git.example',1);
                         INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
                           VALUES('review','https://git.example',1,7,'billing/api','Retries',printf('%040d',0),'open',0);
                         INSERT INTO runs VALUES('run','review','agent:lead',0);
                         INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
                           delivery,reports_presence,run_activity_holds_messages)
                           VALUES('agent:lead','run','agent',CAST('/agent' AS BLOB),'lead',CAST('/work' AS BLOB),'idle',
                           'direct',0,1);",
                    )?;
                    // A claim made with a slot: one that never reached the agent, and one whose
                    // run was registered, so its first turn may have been sent.
                    for (id, submission, run) in [
                        ("00000000-0000-4000-8000-0000000000a1", IN_LINE, None),
                        ("00000000-0000-4000-8000-0000000000a2", STARTED, Some("run")),
                    ] {
                        tx.execute(
                            "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                               settings_revision,source_sha,provider,needs_turn,checkout,common_dir,
                               invocation,run_id,agent_id,agent_home,state,created_at_ms,updated_at_ms)
                             VALUES(?1,?2,?3,'review',?4,1,printf('%040d',0),'agent',1,x'00',x'00',
                               '{\"kind\":\"custom\",\"prompt\":\"p\"}',?5,?6,?7,'pending',1,1)",
                            params![
                                id,
                                key.as_slice(),
                                submission,
                                [1_u8; 32].as_slice(),
                                run,
                                run.map(|_| "lead"),
                                run.map(|_| b"/agent".as_slice()),
                            ],
                        )?;
                    }
                    Ok::<_, Error>(())
                })
                .await
                .unwrap();
            let entered = store
                .queue_launch(operator.clone(), saved_request(IN_LINE, 1))
                .await
                .unwrap();
            let again = store
                .queue_launch(operator.clone(), saved_request(IN_LINE, 1))
                .await
                .unwrap();
            assert_eq!(again, entered);
            let other = store.queue_launch(operator.clone(), saved_request(IN_LINE, 2)).await;
            assert!(matches!(other, Err(Error::Conflict)));
            store
                .queue_launch(operator.clone(), saved_request(STARTED, 1))
                .await
                .unwrap();

            store.recover_launches().await.unwrap();
            let record = |submission: &str| {
                store.launch_record(
                    operator.clone(),
                    Some("review".parse().unwrap()),
                    submission.parse().unwrap(),
                )
            };
            assert!(matches!(record(IN_LINE).await.unwrap(), LaunchRecord::Queued(at) if at == entered));
            let LaunchRecord::Saved(started) = record(STARTED).await.unwrap() else {
                panic!("an attempt that may have started is read from its receipt");
            };
            assert_eq!(started.value.state, LaunchState::Uncertain);
            let saved = store.queued_launches().await.unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].request.submission.as_str(), IN_LINE);
            assert_eq!(saved[0].actor, operator);

            let cancel = || store.cancel_queued_launch(operator.clone(), IN_LINE.parse().unwrap());
            assert_eq!(cancel().await.unwrap(), QueuedCancel::Cancelled);
            assert_eq!(cancel().await.unwrap(), QueuedCancel::Missing);
            let claimed = store.cancel_queued_launch(operator.clone(), STARTED.parse().unwrap());
            assert_eq!(claimed.await.unwrap(), QueuedCancel::Claimed);
            store
                .dequeue_launch(operator.clone(), IN_LINE.parse().unwrap())
                .await
                .unwrap();
            store.recover_launches().await.unwrap();
            assert!(matches!(record(IN_LINE).await.unwrap(), LaunchRecord::Unknown));
            assert!(store.queued_launches().await.unwrap().is_empty());
            let repeat = store.queue_launch(operator.clone(), saved_request(IN_LINE, 1)).await;
            assert!(matches!(repeat, Err(Error::Conflict)));
        });
}

/// Whether every launch left the store's saved line, once its task had its turn.
async fn left_line(store: &Store) -> bool {
    for _ in 0..100 {
        if store.queue.lock().unwrap().is_empty() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

/// The launch request `n` of `input`'s review.
fn request(input: &LaunchInput, n: usize) -> LaunchRequest {
    LaunchRequest {
        review: input.review.clone(),
        submission: nth(n),
        digest: [0; 32],
        requester: LaunchRequester::Dashboard,
        request: "{}".into(),
    }
}

/// A launch of one review by the agent.
fn input() -> LaunchInput {
    let checkout = AbsolutePath::from_canonical("/checkout".into()).unwrap();
    let source = ReviewSource {
        identity: MrIdentity::new(
            GitHostingOrigin::from_canonical("https://host.example.com").unwrap(),
            ProjectId::new("1").unwrap(),
            MergeRequestIid::new("1").unwrap(),
        ),
        project_path: "group/project".into(),
        title: "Change".into(),
        head_sha: "a".repeat(40).parse().unwrap(),
        state: MergeRequestState::Open,
        updated_at_ms: 0,
        author: None,
        draft: false,
    };
    LaunchInput {
        review: "review".parse().unwrap(),
        prior_source: source.clone(),
        source,
        settings: Revision::try_from(1_u64).unwrap(),
        provider: "agent".parse().unwrap(),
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
        rules: Arc::new(Rules::new(&ToolNames {
            git_hosting: "Host".into(),
            issue_tracker: "Tracker".into(),
            answers_by_tool: "Agent".into(),
            answers_elsewhere: "Other agent".into(),
            note_id: IdForm {
                pattern: "[1-9][0-9]{0,18}",
                example: "123456",
                hint: "in digits only, such as 123456",
                exact: "[1-9][0-9]{0,18}",
                description: "A note ID.",
            },
            agents: Vec::new(),
        })),
    }
}

/// The dashboard's request `submission` of the review the saved-line test seeds, with the
/// digest `digest` repeated.
fn saved_request(submission: &str, digest: u8) -> LaunchRequest {
    LaunchRequest {
        review: "review".parse().unwrap(),
        submission: submission.parse().unwrap(),
        digest: [digest; 32],
        requester: LaunchRequester::Dashboard,
        request: "{}".into(),
    }
}
