//! A ticket lookup against a GitLab and a stored history held in memory: the two misses the
//! lookup once made silently.

use std::collections::BTreeMap;
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_protocol::ids::{GitSha, TicketKey};

use super::resolve;
use crate::Error;
use crate::changes::*;
use crate::git_hosting::{GitLabOrigin, MrIdentity};
use crate::queue::ReviewSource;
use crate::settings::workspace::CheckoutBinding;
use crate::sources::{
    AuthenticatedReviewHead, DiscoveryEvidence, HistoryCandidate, HistoryPage, HistoryStart,
    MatchedReview, MergeRequestAddress, OpenListing, ProjectHistoryPage, ProjectHistoryRow,
    ProjectHistoryStore, ReviewResolution, ReviewSourceReader, ReviewTarget, UnverifiedTrack,
    UpdateSeek, WorkflowSnapshot,
};
use crate::workspace::ConfiguredProject;

const KEY: &str = "RQ-41";
/// The watermark the stored history had before the lookup.
const STORED: i64 = 1_700_000_000_000;
/// GitLab's clock when it answers the open pass's first read.
const NOW: i64 = STORED + 10_000;

fn project() -> ConfiguredProject {
    ConfiguredProject {
        origin: GitLabOrigin::from_canonical("https://gitlab.example.com").expect("an origin"),
        project_id: ProjectId::try_from(11_u64).expect("a project ID"),
    }
}

fn key() -> TicketKey {
    KEY.parse().expect("a ticket key")
}

fn iid(number: u64) -> MergeRequestIid {
    MergeRequestIid::try_from(number).expect("an IID")
}

/// One merge request as GitLab holds it now.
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

/// GitLab with `held` merge requests, and an open pass that lists only `listed` of them, as
/// when one moves between GitLab's lists while they are read. `later` replaces the merge
/// request of its IID once the open pass has read what changed.
struct GitLab {
    held: Mutex<Vec<Held>>,
    listed: Vec<u64>,
    later: Mutex<Option<Held>>,
}

impl GitLab {
    fn new(held: Vec<Held>, listed: Vec<u64>, later: Option<Held>) -> Self {
        Self {
            held: Mutex::new(held),
            listed,
            later: Mutex::new(later),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Held>> {
        self.held.lock().expect("GitLab")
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
                    stored.1.insert(row.iid.get(), row.updated_at_ms);
                } else {
                    stored.1.remove(&row.iid.get());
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

impl ReviewSourceReader for GitLab {
    fn ticket_reviews(
        &self,
        _: ConfiguredProject,
        _: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<OpenListing, Error>> {
        let reviews = self
            .held()
            .iter()
            .filter(|held| self.listed.contains(&held.iid))
            .map(|held| MatchedReview {
                review: held.review(),
                keys: vec![key()],
            })
            .collect();
        Box::pin(async move {
            Ok(OpenListing {
                reviews,
                listed_at_ms: Some(NOW),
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
        if let Some(later) = self.later.lock().expect("GitLab").take() {
            held.retain(|held| held.iid != later.iid);
            held.push(later);
        }
        let next = seek
            .next(
                changed.iter().map(|held| (held.updated_at_ms, held.iid)),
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
                    .find(|held| held.iid == candidate.iid.get() && held.names_key())
            })
            .map(|held| MatchedReview {
                review: held.review(),
                keys: vec![key()],
            })
            .collect();
        Box::pin(async move { Ok(verified) })
    }

    fn verify_checkout(
        &self,
        _: ConfiguredProject,
        _: String,
    ) -> BoxFuture<'_, Result<ConfiguredProject, Error>> {
        unreachable!()
    }
    fn verify_launch_checkout(
        &self,
        _: ConfiguredProject,
        _: CheckoutBinding,
    ) -> BoxFuture<'_, Result<(), Error>> {
        unreachable!()
    }
    fn review(&self, _: MrIdentity) -> BoxFuture<'_, Result<ReviewSource, Error>> {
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
    fn reviews(&self, _: ConfiguredProject) -> BoxFuture<'_, Result<Vec<ReviewSource>, Error>> {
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

impl ChangeSource for GitLab {
    fn revision(&self, _: MrIdentity) -> BoxFuture<'_, Result<PatchRevision, Error>> {
        unreachable!()
    }
    fn approvals(
        &self,
        _: MrIdentity,
        _: Option<GitSha>,
        _: Vec<u64>,
    ) -> BoxFuture<'_, Result<ApprovalView, Error>> {
        unreachable!()
    }
    fn files(
        &self,
        _: MrIdentity,
        _: Option<String>,
        _: u32,
        _: u16,
        _: Option<PatchFileSelection>,
        _: Option<PatchPagePreview>,
    ) -> BoxFuture<'_, Result<SourcePage<PatchFile>, Error>> {
        unreachable!()
    }
    fn selected(
        &self,
        _: MrIdentity,
        _: String,
        _: u32,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<SelectedPatch, Error>> {
        unreachable!()
    }
    fn paths(
        &self,
        _: MrIdentity,
        _: String,
        _: String,
        _: Option<PatchPathCursor>,
    ) -> BoxFuture<'_, Result<PatchPathPage, Error>> {
        unreachable!()
    }
    fn patch(
        &self,
        _: MrIdentity,
        _: String,
        _: String,
        _: PatchRead,
    ) -> BoxFuture<'_, Result<PatchBytes, Error>> {
        unreachable!()
    }
    fn patch_source(
        &self,
        _: MrIdentity,
        _: PatchSourceRequest,
    ) -> BoxFuture<'_, Result<PatchSourcePage, Error>> {
        unreachable!()
    }
    fn search(
        &self,
        _: MrIdentity,
        _: PatchSearchRequest,
    ) -> BoxFuture<'_, Result<PatchSearchPage, Error>> {
        unreachable!()
    }
    fn discussions(
        &self,
        _: MrIdentity,
        _: DiscussionPageRequest,
    ) -> BoxFuture<'_, Result<DiscussionPage, Error>> {
        unreachable!()
    }
    fn discussion_drafts(
        &self,
        _: MrIdentity,
        _: DiscussionScope,
    ) -> BoxFuture<'_, Result<DiscussionDrafts, Error>> {
        unreachable!()
    }
    fn discussion_target(
        &self,
        _: MrIdentity,
        _: DiscussionScope,
        _: NoteAddress,
    ) -> BoxFuture<'_, Result<DiscussionTarget, Error>> {
        unreachable!()
    }
}

fn found(resolution: ReviewResolution) -> u64 {
    match resolution {
        ReviewResolution::Found(review) => review.identity.iid().get(),
        ReviewResolution::Ambiguous(urls) => panic!("ambiguous: {urls:?}"),
    }
}

/// GitLab began to merge !7 between the reads of its open and merging lists, so the open pass
/// listed only !3. Both name the ticket: the answer is both, not !3 alone. No history is stored,
/// and an open match answers without one.
#[tokio::test]
async fn an_open_merge_request_the_lists_moved_is_still_found() {
    let gitlab = GitLab::new(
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
    let resolved = resolve(&store, &gitlab, vec![project()], key())
        .await
        .expect("an answer");
    let ReviewResolution::Ambiguous(urls) = resolved else {
        panic!("one match where there are two");
    };
    assert_eq!(
        urls,
        [
            "https://gitlab.example.com/acme/billing/-/merge_requests/7",
            "https://gitlab.example.com/acme/billing/-/merge_requests/3",
        ]
    );
    assert_eq!(store.0.lock().expect("the store").0, None);
}

/// No history is stored yet, and the merged !5 names the ticket in its source branch alone,
/// which GitLab's own search does not read. The lookup scans the history, saves it and
/// answers !5; asking again finds it in the stored history.
#[tokio::test]
async fn a_merge_request_named_only_in_its_branch_is_found_without_stored_history() {
    let gitlab = GitLab::new(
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
        let resolved = resolve(&store, &gitlab, vec![project()], key())
            .await
            .expect("an answer");
        assert_eq!(found(resolved), 5);
    }
    let stored = store.0.lock().expect("the store");
    // The scan counts as seen only what changed a minute before the newest update its one page
    // held, as GitLab made the page at a clock past that update.
    assert_eq!(stored.0, Some(STORED - 60_000));
    assert_eq!(stored.1.keys().copied().collect::<Vec<_>>(), [5]);
}

/// The stored history holds !8 as closed, and GitLab reopens it after the open pass has read
/// it closed. Bringing the history up to date removes the closed !8, so the closed pass would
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
    let gitlab = GitLab::new(vec![closed], Vec::new(), Some(reopened));
    let store = Store::default();
    {
        let mut stored = store.0.lock().expect("the store");
        stored.0 = Some(STORED);
        stored.1.insert(8, STORED - 1_000);
    }
    let resolved = resolve(&store, &gitlab, vec![project()], key())
        .await
        .expect("an answer");
    assert_eq!(found(resolved), 8);
    assert!(store.0.lock().expect("the store").1.is_empty());
}
