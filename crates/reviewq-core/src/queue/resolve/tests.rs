//! A ticket lookup against a Git host and a stored history held in memory: the two misses the
//! lookup once made silently, and a lookup cut short that goes on.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_protocol::ids::{ProviderId, TicketKey};

use tokio::time::Instant;

use super::{LOOKUP_TIME, Lookup, Phase, ReviewResolution, resolve_ticket};
use crate::Error;
use crate::providers::ProviderTexts;
use crate::providers::git_hosting::provider::{
    AuthenticatedReviewHead, DiscoveryEvidence, HistoryCandidate, Listed, ListedReview,
    MergeRequestAddress, ProjectHistoryPage, ProjectHistoryRow, ReviewList, ReviewListing,
    ReviewPage, ReviewTarget, UnverifiedTrack, WorkflowSnapshot,
};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::git_hosting::update_seek::UpdateSeek;
use crate::providers::git_hosting::{GitHostingOrigin, MrIdentity};
use crate::queue::history::{HistoryPage, HistorySource, HistoryStart, ProjectHistoryStore};
use crate::queue::refresh::MatchedReview;
use crate::settings::workspace::CheckoutBinding;

/// The sentences of the Git host held in memory.
static TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("host"),
    sentence: |_, _| "".into(),
};
const KEY: &str = "RQ-41";
/// The watermark the stored history had before the lookup.
const STORED: i64 = 1_700_000_000_000;
/// The Git host's clock when it answers the open pass's first read.
const NOW: i64 = STORED + 10_000;

/// One merge request as the Git host holds it now.
#[derive(Clone)]
struct Held {
    iid: u64,
    title: &'static str,
    branch: &'static str,
    state: MergeRequestState,
    updated_at_ms: i64,
}

impl Held {
    fn review(&self) -> ReviewSource {
        let project = project();
        ReviewSource {
            identity: MrIdentity::new(project.origin, project.project_id, iid(self.iid)),
            project_path: "acme/billing".to_owned(),
            title: self.title.to_owned(),
            head_sha: "4f3c2b1a4f3c2b1a4f3c2b1a4f3c2b1a4f3c2b1a"
                .parse()
                .expect("a SHA"),
            state: self.state,
            updated_at_ms: self.updated_at_ms,
            author: None,
            draft: false,
        }
    }

    fn names_key(&self) -> bool {
        [self.title, self.branch]
            .iter()
            .any(|field| field.to_ascii_uppercase().contains(KEY))
    }
}

/// The Git host with `held` merge requests, and an open pass that lists only `listed` of them,
/// as when one moves between the Git host's lists while they are read. `later` replaces the
/// merge request of its IID once the open pass has read what changed. When `cut`, the open
/// list's first page holds one other merge request, and the first read of its second page
/// waits past any lookup's deadline. Each candidate it confirms takes it `check`.
struct Host {
    held: Mutex<Vec<Held>>,
    listed: Vec<u64>,
    later: Mutex<Option<Held>>,
    cut: bool,
    check: Duration,
    first_pages: AtomicU32,
    waited: AtomicBool,
}

impl Host {
    fn new(held: Vec<Held>, listed: Vec<u64>, later: Option<Held>) -> Self {
        Self {
            held: Mutex::new(held),
            listed,
            later: Mutex::new(later),
            cut: false,
            check: Duration::ZERO,
            first_pages: AtomicU32::new(0),
            waited: AtomicBool::new(false),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Held>> {
        self.held.lock().expect("the host")
    }

    /// This host as a lookup reads it, with the sentences held in memory.
    fn source(&self) -> HistorySource<'_> {
        HistorySource {
            listing: self,
            texts: &TEXTS,
            short_name: "Host",
        }
    }
}

impl ReviewListing for Host {
    fn project_path(&self, _: ConfiguredProject) -> BoxFuture<'_, Result<String, Error>> {
        Box::pin(async move { Ok("acme/billing".to_owned()) })
    }

    fn review_page(
        &self,
        _: ConfiguredProject,
        _: String,
        list: ReviewList,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ReviewPage, Error>> {
        let cut = self.cut && list == ReviewList::Open;
        if cut && seek.since().is_none() {
            self.first_pages.fetch_add(1, Ordering::Relaxed);
            let other = Held {
                iid: 2,
                title: "Unrelated",
                branch: "chore/deps",
                state: MergeRequestState::Open,
                updated_at_ms: STORED - 86_400_000,
            };
            let next = seek
                .next([other.updated_at_ms], Some(iid(other.iid)), None, None)
                .expect("a row in order");
            let rows = vec![ListedReview {
                iid: iid(other.iid),
                keys: Vec::new(),
                listed: Listed::Review(other.review()),
            }];
            return Box::pin(async move {
                Ok(ReviewPage {
                    rows,
                    more: true,
                    next,
                    answered_at_ms: Some(NOW),
                })
            });
        }
        let wait = cut && !self.waited.swap(true, Ordering::Relaxed);
        let rows = self
            .held()
            .iter()
            .filter(|held| list == ReviewList::Open && self.listed.contains(&held.iid))
            .map(|held| ListedReview {
                iid: iid(held.iid),
                keys: vec![key()],
                listed: Listed::Review(held.review()),
            })
            .collect();
        Box::pin(async move {
            if wait {
                tokio::time::sleep(2 * LOOKUP_TIME).await;
            }
            Ok(ReviewPage {
                rows,
                more: false,
                next: seek,
                answered_at_ms: Some(NOW),
            })
        })
    }

    fn project_history_page(
        &self,
        _: ConfiguredProject,
        seek: UpdateSeek,
    ) -> BoxFuture<'_, Result<ProjectHistoryPage, Error>> {
        let mut held = self.held();
        let mut changed: Vec<_> = held
            .iter()
            .filter(|held| seek.since().is_none_or(|since| held.updated_at_ms >= since))
            .cloned()
            .collect();
        changed.sort_by_key(|held| held.updated_at_ms);
        assert_eq!(seek.skip(), 0, "a short list fits one page");
        if let Some(later) = self.later.lock().expect("the host").take() {
            held.retain(|held| held.iid != later.iid);
            held.push(later);
        }
        let next = seek
            .next(
                changed.iter().map(|held| held.updated_at_ms),
                changed.last().map(|held| iid(held.iid)),
                None,
                None,
            )
            .expect("rows in order");
        let rows = changed
            .into_iter()
            .map(|held| ProjectHistoryRow {
                iid: iid(held.iid),
                title: held.title.to_owned(),
                branch: held.branch.to_owned(),
                updated_at_ms: held.updated_at_ms,
                closed: held.state != MergeRequestState::Open,
                keys: if held.names_key() {
                    vec![key()]
                } else {
                    Vec::new()
                },
            })
            .collect();
        Box::pin(async move {
            Ok(ProjectHistoryPage {
                rows,
                more: false,
                next,
            })
        })
    }

    fn project_latest_update(
        &self,
        _: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>> {
        let newest = self.held().iter().map(|held| held.updated_at_ms).max();
        Box::pin(async move { Ok(newest) })
    }

    fn verify_history_candidates(
        &self,
        _: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> BoxFuture<'_, Result<Vec<MatchedReview>, Error>> {
        let held = self.held();
        let verified = candidates
            .iter()
            .filter_map(|candidate| {
                held.iter()
                    .find(|held| held.iid == iid_number(&candidate.iid) && held.names_key())
            })
            .map(|held| MatchedReview {
                identity: held.review().identity,
                review: Some(held.review()),
                keys: vec![key()],
            })
            .collect();
        let check = self.check;
        Box::pin(async move {
            tokio::time::sleep(check).await;
            Ok(verified)
        })
    }

    fn verify_launch_checkout(
        &self,
        _: ConfiguredProject,
        _: CheckoutBinding,
    ) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }
    fn review(&self, _: MrIdentity) -> BoxFuture<'_, Result<Option<ReviewSource>, Error>> {
        unreachable!()
    }
    fn trackable_review(
        &self,
        _: Vec<ConfiguredProject>,
        _: String,
    ) -> BoxFuture<'_, Result<UnverifiedTrack, Error>> {
        unreachable!()
    }
    fn authenticated_review_head(
        &self,
        _: MrIdentity,
    ) -> BoxFuture<'_, Result<AuthenticatedReviewHead, Error>> {
        unreachable!()
    }
    fn workflow_snapshot(&self, _: MrIdentity) -> BoxFuture<'_, Result<WorkflowSnapshot, Error>> {
        unreachable!()
    }
    fn discovery_evidence(&self, _: MrIdentity) -> BoxFuture<'_, Result<DiscoveryEvidence, Error>> {
        unreachable!()
    }
    fn resolve(
        &self,
        _: Vec<ConfiguredProject>,
        _: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        unreachable!()
    }
    fn named(&self, _: &str) -> Result<ReviewTarget, Error> {
        unreachable!()
    }
    fn rate_pause(&self) -> std::time::Duration {
        unreachable!()
    }
}

/// The stored history: its watermark and the closed merge requests that name the ticket.
#[derive(Default)]
struct Store(Mutex<(Option<i64>, BTreeMap<u64, i64>)>);

impl ProjectHistoryStore for Store {
    fn project_history_start(
        &self,
        _: ConfiguredProject,
    ) -> BoxFuture<'_, Result<HistoryStart, Error>> {
        let watermark = self.0.lock().expect("the store").0;
        Box::pin(async move {
            Ok(HistoryStart {
                settings: Revision::ZERO,
                watermark,
                // Every scan here reads to the end.
                resume: None,
            })
        })
    }

    fn save_project_history(
        &self,
        _: ConfiguredProject,
        page: HistoryPage,
    ) -> BoxFuture<'_, Result<(), Error>> {
        let mut stored = self.0.lock().expect("the store");
        let reaches = page.from.is_none() || stored.0.is_some();
        if reaches {
            if page
                .from
                .is_none_or(|from| stored.0.is_none_or(|known| known >= from))
            {
                stored.0 = Some(stored.0.unwrap_or(i64::MIN).max(page.watermark));
            }
            for row in page.rows {
                if row.closed && row.keys.contains(&key()) {
                    stored.1.insert(iid_number(&row.iid), row.updated_at_ms);
                } else {
                    stored.1.remove(&iid_number(&row.iid));
                }
            }
        }
        Box::pin(async move {
            if reaches {
                Ok(())
            } else {
                Err(Error::Conflict)
            }
        })
    }

    fn project_history_candidates(
        &self,
        _: ConfiguredProject,
        _: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<Option<Vec<HistoryCandidate>>, Error>> {
        let stored = self.0.lock().expect("the store");
        let candidates = stored.0.map(|_| {
            stored
                .1
                .iter()
                .map(|(number, updated_at_ms)| HistoryCandidate {
                    iid: iid(*number),
                    keys: vec![key()],
                    updated_at_ms: *updated_at_ms,
                })
                .collect()
        });
        Box::pin(async move { Ok(candidates) })
    }
}

fn project() -> ConfiguredProject {
    ConfiguredProject {
        origin: GitHostingOrigin::from_canonical("https://host.example.com").expect("an origin"),
        project_id: ProjectId::new("11").expect("a project ID"),
    }
}

fn key() -> TicketKey {
    KEY.parse().expect("a ticket key")
}

fn iid(number: u64) -> MergeRequestIid {
    MergeRequestIid::new(&number.to_string()).expect("an IID")
}

fn iid_number(iid: &MergeRequestIid) -> u64 {
    iid.as_str().parse().expect("a decimal IID")
}

/// The merge request's web link as the Git host held in memory writes it.
fn web_url(review: &ReviewSource) -> Result<String, Error> {
    let identity = &review.identity;
    let (origin, path) = (identity.origin().as_str(), &review.project_path);
    Ok(format!(
        "{origin}/{path}/-/merge_requests/{}",
        identity.iid()
    ))
}

/// A lookup's deadline, from now.
fn deadline() -> Instant {
    Instant::now() + LOOKUP_TIME
}

fn found(lookup: Lookup) -> u64 {
    match lookup {
        Lookup::Answered(ReviewResolution::Found(review)) => iid_number(review.identity.iid()),
        Lookup::Answered(ReviewResolution::Ambiguous(urls)) => panic!("ambiguous: {urls:?}"),
        Lookup::Answered(ReviewResolution::Unfinished(_)) | Lookup::Unfinished(_) => {
            panic!("not finished")
        }
    }
}

/// The Git host began to merge !7 between the reads of its open and merging lists, so the open
/// pass listed only !3. Both name the ticket: the answer is both, not !3 alone. No history is
/// stored, and an open match answers without one.
#[tokio::test]
async fn an_open_merge_request_the_lists_moved_is_still_found() {
    let host = Host::new(
        vec![
            Held {
                iid: 3,
                title: "RQ-41 Update the fixture",
                branch: "rq-41-fixture",
                state: MergeRequestState::Open,
                updated_at_ms: STORED - 86_400_000,
            },
            Held {
                iid: 7,
                title: "Follow-up for RQ-41",
                branch: "follow-up",
                state: MergeRequestState::Open,
                updated_at_ms: STORED + 5_000,
            },
        ],
        vec![3],
        None,
    );
    let store = Store::default();
    let resolved = resolve_ticket(
        &store,
        host.source(),
        vec![project()],
        key(),
        Phase::start(),
        deadline(),
        &web_url,
    )
    .await
    .expect("an answer");
    let Lookup::Answered(ReviewResolution::Ambiguous(urls)) = resolved else {
        panic!("one match where there are two");
    };
    assert_eq!(
        urls,
        [
            "https://host.example.com/acme/billing/-/merge_requests/7",
            "https://host.example.com/acme/billing/-/merge_requests/3",
        ]
    );
    assert_eq!(store.0.lock().expect("the store").0, None);
}

/// No history is stored yet, and the merged !5 names the ticket in its source branch alone,
/// which the Git host's own search does not read. The lookup scans the history, saves it and
/// answers !5; asking again finds it in the stored history.
#[tokio::test]
async fn a_merge_request_named_only_in_its_branch_is_found_without_stored_history() {
    let host = Host::new(
        vec![
            Held {
                iid: 5,
                title: "Speed up the export",
                branch: "feature/RQ-41-export",
                state: MergeRequestState::Merged,
                updated_at_ms: STORED - 3_600_000,
            },
            Held {
                iid: 6,
                title: "Unrelated",
                branch: "chore/deps",
                state: MergeRequestState::Closed,
                updated_at_ms: STORED,
            },
        ],
        Vec::new(),
        None,
    );
    let store = Store::default();
    for _ in 0..2 {
        let resolved = resolve_ticket(
            &store,
            host.source(),
            vec![project()],
            key(),
            Phase::start(),
            deadline(),
            &web_url,
        )
        .await
        .expect("an answer");
        assert_eq!(found(resolved), 5);
    }
    let stored = store.0.lock().expect("the store");
    // The scan counts as seen only what changed a minute before the newest update its one page
    // held, as the Git host made the page at a clock past that update.
    assert_eq!(stored.0, Some(STORED - 60_000));
    assert_eq!(stored.1.keys().copied().collect::<Vec<_>>(), [5]);
}

/// The stored history holds !8 as closed, and the Git host reopens it after the open pass has
/// read it closed. Bringing the history up to date removes the closed !8, so the closed pass would
/// find nothing; the lookup answers the reopened !8 instead.
#[tokio::test]
async fn a_merge_request_reopened_after_the_open_pass_is_found() {
    let closed = Held {
        iid: 8,
        title: "RQ-41 Retry the export",
        branch: "retry-export",
        state: MergeRequestState::Closed,
        updated_at_ms: STORED - 1_000,
    };
    let reopened = Held {
        state: MergeRequestState::Open,
        updated_at_ms: STORED + 8_000,
        ..closed.clone()
    };
    let host = Host::new(vec![closed], Vec::new(), Some(reopened));
    let store = Store::default();
    {
        let mut stored = store.0.lock().expect("the store");
        stored.0 = Some(STORED);
        stored.1.insert(8, STORED - 1_000);
    }
    let resolved = resolve_ticket(
        &store,
        host.source(),
        vec![project()],
        key(),
        Phase::start(),
        deadline(),
        &web_url,
    )
    .await
    .expect("an answer");
    assert_eq!(found(resolved), 8);
    assert!(store.0.lock().expect("the store").1.is_empty());
}

/// The deadline comes while the open list's second page is read. The lookup answers that it
/// is not done, with where it stopped, and the same lookup from there reads that page, not the
/// first again, and finds !3 on it.
#[tokio::test(start_paused = true)]
async fn a_lookup_cut_short_in_its_open_pass_goes_on_from_where_it_stopped() {
    let host = Host {
        cut: true,
        ..Host::new(
            vec![Held {
                iid: 3,
                title: "RQ-41 Update the fixture",
                branch: "rq-41-fixture",
                state: MergeRequestState::Open,
                updated_at_ms: STORED - 1_000,
            }],
            vec![3],
            None,
        )
    };
    let store = Store::default();
    let cut = resolve_ticket(
        &store,
        host.source(),
        vec![project()],
        key(),
        Phase::start(),
        deadline(),
        &web_url,
    )
    .await
    .expect("an answer");
    let Lookup::Unfinished(phase) = cut else {
        panic!("an answer before the deadline");
    };
    // The cursor carries the phase as its JSON.
    let phase: Phase = serde_json::to_vec(&phase)
        .and_then(|json| serde_json::from_slice(&json))
        .expect("the phase as JSON");
    let resolved = resolve_ticket(
        &store,
        host.source(),
        vec![project()],
        key(),
        phase,
        deadline(),
        &web_url,
    )
    .await
    .expect("an answer");
    assert_eq!(found(resolved), 3);
    assert_eq!(host.first_pages.load(Ordering::Relaxed), 1);
    assert_eq!(store.0.lock().expect("the store").0, None);
}

/// The stored history holds 500 closed merge requests that no longer name the ticket, and the
/// Git host takes a second to confirm each. Each call confirms what its time allows and the
/// next goes on after the last one confirmed, so the lookup ends, here on its seventh call.
#[tokio::test(start_paused = true)]
async fn a_lookup_over_many_stale_candidates_ends() {
    let stale = |iid| Held {
        iid,
        title: "Unrelated",
        branch: "chore/deps",
        state: MergeRequestState::Closed,
        updated_at_ms: STORED - i64::try_from(iid).expect("a small IID") * 1_000,
    };
    let host = Host {
        check: Duration::from_secs(1),
        ..Host::new((1..=500).map(stale).collect(), Vec::new(), None)
    };
    let store = Store::default();
    {
        let mut stored = store.0.lock().expect("the store");
        stored.0 = Some(STORED);
        stored.1 = (1..=500)
            .map(|iid| (iid, stale(iid).updated_at_ms))
            .collect();
    }
    let mut phase = Phase::start();
    let mut calls = 0;
    loop {
        calls += 1;
        assert!(calls <= 20, "the lookup ends");
        let lookup = resolve_ticket(
            &store,
            host.source(),
            vec![project()],
            key(),
            phase,
            deadline(),
            &web_url,
        )
        .await;
        phase = match lookup {
            Ok(Lookup::Unfinished(phase)) => serde_json::to_vec(&phase)
                .and_then(|json| serde_json::from_slice(&json))
                .expect("the phase as JSON"),
            Err(Error::NotFound) => break,
            Ok(_) => panic!("no merge request names the ticket"),
            Err(error) => panic!("{error:?}"),
        };
    }
    assert_eq!(calls, 7);
}
