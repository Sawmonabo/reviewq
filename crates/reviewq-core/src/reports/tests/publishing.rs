//! Publishing a version: the conditional commit, follow-up closes and full-review checks.

use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::api::notifications::{InboxView, NotificationKind};
use reviewq_protocol::api::reports::{
    ArtifactStats, ClosingVerdict, Coverage, Descriptor, DiscussionAssessment, DispositionPatch,
    DispositionRequest, FailureKind, FindingConclusion, NoteSection, PassKind, ReportDeliveryState,
    ReportRevision, Severity, Verdict, VersionKind,
};
use reviewq_protocol::ids::numbers::{RecordRevision, Revision, SafeCount};
use reviewq_protocol::ids::{
    DiscussionId, FindingId, GitSha, ReceiptId, ReportHash, ResourceId, RunId,
};
use reviewq_protocol::tools::managing::FindingState;
use reviewq_protocol::tools::reviewing::SubmitReview;
use reviewq_protocol::tools::reviewing::results::SubmitReceipt as SubmitReply;
use reviewq_utils::fs::AbsolutePath;
use sha2::{Digest, Sha256};

use super::agent;
use super::{SHA, activity, call, fields, file_notes, lead, lead_idle, open, presence, run, short};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::queue::ManagementFilter;
use crate::reports::{
    CardSpan, ClosingCommit, ClosingRead, ClosingSnapshot, CommitKind, Composed, FailureRecord,
    FindingAssessment, FindingOutcome, FindingPatch, NewVersion, PublishCommit, PublishOutcome,
    RecordWrite, ReportLinks, SectionSpan, Span, VersionFacts,
};
use crate::reports::{
    Collection, ContextRequest, FindingSelection, PageLimit, PublishedFinding, ReportEdits,
    RevisionEvidence,
};
use crate::reports::{settle_due, submit_review};
use reviewq_protocol::api::followups::{NextAction, ResultKind};

#[test]
fn publish_is_conditional() {
    run(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("publish.sqlite3")).unwrap();
        let store = open(path).await;
        let actor = Actor::local_operator();
        let run_id: RunId = "run".parse().unwrap();
        file(&store, "file", &fields().title, true).await;
        let page = store
            .reports()
            .draft_page(&agent(), lead(), short(), None)
            .await;
        let pass = page.unwrap().pass.unwrap();
        store
            .reports()
            .record_failure(FailureRecord {
                run: run_id.clone(),
                pass: Some(pass.id),
                kind: FailureKind::UnfinishedReview,
                reason:
                    "The lead's last turn ended without closing the review. 1 finding is saved."
                        .into(),
                sequence: Revision::try_from(1_i64).unwrap(),
                turn: None,
            })
            .await
            .unwrap();
        assert_eq!(inbox(&store).await, [NotificationKind::ReportFailed]);

        // A record saved after the snapshot makes the commit stale.
        let early = closing(&store, "finish").await;
        file_notes(&store, &[NoteSection::Summary]).await;
        let outcome = store.reports().commit_publish(full_review(early)).await;
        assert_eq!(outcome.unwrap(), PublishOutcome::Stale);
        let view = store
            .reports()
            .read_version(actor.clone(), run_id.clone(), None, false);
        let view = view.await.unwrap().value;
        assert!(view.report.is_none());
        assert_eq!(view.delivery.unwrap().state, ReportDeliveryState::Failed);

        // A current snapshot publishes, closes the pass, resolves the failure and takes its
        // notification out of the inbox.
        let current = closing(&store, "finish").await;
        let PublishOutcome::Published(receipt) = store
            .reports()
            .commit_publish(full_review(current))
            .await
            .unwrap()
        else {
            panic!("a current snapshot publishes");
        };
        assert_eq!(inbox(&store).await, [NotificationKind::ReportReady]);
        let view = store
            .reports()
            .read_version(actor.clone(), run_id.clone(), None, false);
        let view = view.await.unwrap().value;
        assert_eq!(
            view.report.unwrap().reference.receipt_id.as_str(),
            receipt.as_str()
        );
        assert_eq!(view.delivery.unwrap().state, ReportDeliveryState::Saved);
        let page = store
            .reports()
            .draft_page(&agent(), lead(), short(), None)
            .await;
        assert!(page.unwrap().pass.is_none());
        let history = history_page(&store, &run_id).await;
        assert_eq!(history.items.len(), 1);
        assert_eq!(history.items[0].0.verdict, Verdict::RequestChanges);
        let findings = FindingSelection {
            state: FindingState::Open,
            kind: None,
            full_text: false,
        };
        let context = store
            .reports()
            .read_context(
                actor.clone(),
                run_id.clone(),
                ContextRequest {
                    receipt: None,
                    collection: Collection::Findings,
                    findings,
                    after: None,
                    limit: PageLimit::new(Some(10)).unwrap(),
                },
            )
            .await
            .unwrap()
            .value;
        let [
            (
                Descriptor::Finding {
                    finding_id: id,
                    details: Some(details),
                    ..
                },
                _,
            ),
        ] = context.items.as_slice()
        else {
            panic!("the version's finding has its details");
        };
        assert_eq!(
            (id.as_str(), details.consequence.as_str()),
            ("F-01", fields().consequence.as_str())
        );

        // A disposition saved after the snapshot makes the commit stale.
        let raced = closing(&store, "finish-again").await;
        store
            .reports()
            .set_disposition(
                actor.clone(),
                run_id.clone(),
                DispositionRequest {
                    submission_id: uuid::Uuid::new_v4().to_string().parse().unwrap(),
                    expected_version: Revision::try_from(0_i64).unwrap(),
                    receipt_id: receipt.as_str().parse().unwrap(),
                    finding_id: "F-01".parse().unwrap(),
                    disposition: DispositionPatch {
                        blocking: Some(false),
                        publication: None,
                        reason: "Accepted risk for this release.".into(),
                    },
                },
            )
            .await
            .unwrap();
        let outcome = store.reports().commit_publish(full_review(raced)).await;
        assert_eq!(outcome.unwrap(), PublishOutcome::Stale);
        assert_eq!(history_page(&store, &run_id).await.items.len(), 1);

        // A selected-thread close that changed nothing completes the batch as unchanged.
        // The idle lead has not started the delivered batch, so the run does not settle yet.
        select_thread(&store, receipt.as_str()).await;
        assert_eq!(lead_idle(&store).await, [false]);
        presence::restarted_presence(&store).await;
        let selected = closing(&store, "finish-thread").await;
        let kind = selected.snapshot.pass.as_ref().map(|pass| pass.kind);
        assert_eq!(kind, Some(PassKind::SelectedThreads));
        // The cover carries the review's issue tracker link, its ticket and the note its
        // monitored discussion resolves to.
        let cover = &selected.snapshot.cover;
        let tracker = Some("https://tracker.example");
        let links = ReportLinks::new("https://git.example", "billing/api", &cover.iid, tracker);
        assert_eq!(cover.links, links.unwrap());
        assert_eq!(
            (cover.tickets.as_slice(), cover.thread_notes.get("D1")),
            (["RQ-41".parse().unwrap()].as_slice(), Some(&"9001".into()))
        );
        // An unchanged result names the current version.
        let current = selected.snapshot.parent.as_ref().unwrap();
        let sha256 = current.summary.reference.sha256.clone();
        let head = selected.snapshot.guard.head.as_ref().unwrap();
        let ack = acknowledgement(ResultKind::Unchanged, head, sha256);
        let commit = PublishCommit {
            guard: selected.snapshot.guard,
            kind: CommitKind::Closing(Box::new(ClosingCommit {
                call: selected.caller,
                ack,
                assessments: vec![DiscussionAssessment {
                    discussion_id: DiscussionId::new("D1").unwrap(),
                    conclusion: FindingConclusion::StillPresent,
                    reason: "The retry still builds a fresh key.".into(),
                    finding_ids: vec![FindingId::new(1).unwrap()],
                    next_action: NextAction::Review,
                }],
                version: None,
            })),
        };
        assert_eq!(
            store.reports().commit_publish(commit).await.unwrap(),
            PublishOutcome::Unchanged
        );
        assert_eq!(history_page(&store, &run_id).await.items.len(), 1);
        let completed: (String, String) = store
            .store()
            .read(|db| {
                Ok::<_, Error>(db.query_row(
                    "SELECT b.state, r.kind FROM followup_batches b
                     JOIN followup_results r USING(review_id, batch_id) WHERE b.batch_id='batch'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(completed, ("completed".into(), "unchanged".into()));

        // A full review covers what the lead did since it last closed, even when settling
        // published an update in between.
        assess(&store, "assess-1", 1).await;
        file(&store, "file-2", "Refund skips the account lock", false).await;
        // Until a version publishes them, the new F-02 and F-01's outcome are the lead's
        // draft: the managing reads see the published F-01 alone, and no search finds F-02.
        assert_eq!(
            published_findings(&store).await,
            [("F-01".into(), fields().title, false)]
        );
        assert_eq!(found_by_title(&store, "account lock").await, None);
        assert_eq!(
            found_by_title(&store, "same invoice").await,
            Some("F-01".into())
        );
        activity(&store, "idle").await;
        settle_due(&store.reports()).await.unwrap();
        assert_eq!(versions(&store).await, ["full_review", "update"]);
        // That update shows F-02 with no proposed comment, so even a call that would only
        // restate it is refused.
        let uncommented = "Each finding still open needs a proposed comment before the review is submitted. Please draft one for the finding listed at the end with save_finding: give id, expectedRevision and proposedComment, and replyToNote when the comment answers an existing Host comment. A comment must be concise and brief. Then call submit_review again. Everything already saved is kept. Still without one: F-02.";
        let Err(Error::InvalidFields(errors)) = restate(&store, "close-restating").await else {
            panic!("a missing comment is a field error");
        };
        assert_eq!(
            errors
                .iter()
                .map(|error| &*error.message)
                .collect::<Vec<_>>(),
            [uncommented]
        );
        // A full review is refused, keeping every record, until the sections it needs are saved
        // and every finding still open has a proposed comment.
        let Err(Error::InvalidFields(errors)) =
            finish_full_review(&store, "close-without-notes").await
        else {
            panic!("missing notes are a field error");
        };
        assert_eq!(
            errors
                .iter()
                .map(|error| &*error.message)
                .collect::<Vec<_>>(),
            [
                "A full review, which includes the first version of a review, needs the rationale, flow, changes and verification sections, which are not saved yet. Save each with save_section, then call submit_review again. Everything already saved is kept.",
                uncommented,
            ]
        );
        let comment = FindingPatch {
            proposed_comment: Some(Some("Take the account lock before the refund.".into())),
            ..FindingPatch::default()
        };
        change(&store, "comment-2", 1, comment).await;
        let needed = [
            NoteSection::Rationale,
            NoteSection::Flow,
            NoteSection::Changes,
            NoteSection::Verification,
        ];
        file_notes(&store, &needed).await;
        finish_full_review(&store, "close-full").await.unwrap();
        // A finding on the current version that the lead neither changed nor assessed since
        // that close still refuses one. An assessment equal to the stored one counts.
        file(&store, "file-3", "Export drops the currency", true).await;
        assert_eq!(untouched(&store, "close-skipped").await, ["F-01", "F-02"]);
        assess(&store, "assess-1-again", 2).await;
        assert_eq!(untouched(&store, "close-one-left").await, ["F-02"]);
        reseverity(&store, "reseverity-2", 2, Severity::P2).await;
        let closed = finish_full_review(&store, "close-all").await.unwrap();
        assert_eq!(
            versions(&store).await,
            ["full_review", "update", "full_review", "full_review"]
        );
        // A closing call answered with the current version still moves where the next full
        // review starts, also for a full review whose snapshot was read before it.
        assess(&store, "assess-1-equal", 2).await;
        let racing = closing(&store, "close-racing").await;
        let answered = restate(&store, "close-answered").await;
        assert_eq!(answered.unwrap().receipt_id, closed.receipt_id);
        let raced = store.reports().commit_publish(full_review(racing)).await;
        assert_eq!(raced.unwrap(), PublishOutcome::Stale);
        reseverity(&store, "reseverity-2-again", 3, Severity::P1).await;
        let refused = untouched(&store, "close-after-answer").await;
        assert_eq!(refused, ["F-01", "F-03"]);
        store.close().await.unwrap();
    });
}

async fn closing(store: &Core, id: &str) -> ClosingSnapshot {
    match store
        .reports()
        .closing_snapshot(&agent(), call(id))
        .await
        .unwrap()
    {
        ClosingRead::Current(snapshot) => *snapshot,
        _ => panic!("the lead's new closing call reads a snapshot"),
    }
}

/// A closing acknowledgement with empty lists, naming `receipt` with `sha256`.
fn acknowledgement(result: ResultKind, receipt: &ReceiptId, sha256: ReportHash) -> SubmitReply {
    SubmitReply {
        receipt_id: ResourceId::new(receipt.as_str()).unwrap(),
        sha256,
        result,
        new: Vec::new(),
        updated: Vec::new(),
        retired: Vec::new(),
        carried: 0,
        by_subagents: Vec::new(),
    }
}

/// A full review whose text holds one card per active finding and one section.
fn full_review(closing: ClosingSnapshot) -> PublishCommit {
    let mut text = String::from(
        "[api](https://git.example/billing/api) · [MR !7](https://git.example/billing/api/-/merge_requests/7)\n\n",
    );
    let mut cards = Vec::new();
    for finding in closing
        .snapshot
        .findings
        .iter()
        .filter(|finding| finding.record.is_active())
    {
        let start = text.len();
        text.push_str(&format!(
            "### {} {}\n\n",
            finding.record.id, finding.record.fields.title
        ));
        cards.push(CardSpan {
            id: finding.record.id,
            span: span(&text, start),
        });
    }
    let start = text.len();
    text.push_str("## Verification and limits\n\nNot recorded.\n");
    let sections = vec![SectionSpan {
        title: "Verification and limits".into(),
        span: span(&text, start),
    }];
    let count = |value: usize| SafeCount::new(value as u64).unwrap();
    let stats = ArtifactStats {
        byte_length: count(text.len()),
        total_code_points: count(text.chars().count()),
        line_count: count(text.lines().count()),
        max_line_bytes: count(text.lines().map(str::len).max().unwrap_or(0)),
    };
    let sha: GitSha = SHA.parse().unwrap();
    let sha256 = ReportHash::from_sha256(Sha256::digest(text.as_bytes()).into());
    let receipt: ReceiptId = uuid::Uuid::new_v4().to_string().parse().unwrap();
    PublishCommit {
        guard: closing.snapshot.guard,
        kind: CommitKind::Closing(Box::new(ClosingCommit {
            call: closing.caller,
            ack: acknowledgement(ResultKind::Final, &receipt, sha256.clone()),
            assessments: Vec::new(),
            version: Some(NewVersion {
                receipt,
                facts: VersionFacts {
                    kind: VersionKind::FullReview,
                    verdict: Verdict::RequestChanges,
                    reviewed: RevisionEvidence::Exact(sha.clone()),
                    coverage: Coverage::FullMr,
                    coverage_source_sha: None,
                    coverage_target_sha: None,
                    full_mr_reviewed_sha: Some(sha),
                    checked_at_ms: closing.snapshot.cover.read_at_ms,
                    new_attention: true,
                },
                composed: Composed {
                    sha256,
                    stats,
                    cards,
                    sections,
                    text,
                },
                changes: ReportEdits::default(),
            }),
        })),
    }
}

/// The span from byte `start` to the end of `text`, which is ASCII here.
fn span(text: &str, start: usize) -> Span {
    Span {
        bytes: start..text.len(),
        scalar_offset: start as u64,
        scalar_length: (text.len() - start) as u64,
    }
}

/// The kinds of the notifications the inbox lists, read or unread.
async fn inbox(store: &Core) -> Vec<NotificationKind> {
    let page = store
        .notifications()
        .inbox(Actor::local_operator(), InboxView::All, Some(10), None)
        .await
        .unwrap();
    let page = serde_json::to_value(page.value).unwrap();
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap().parse().unwrap())
        .collect()
}

/// Starts a selected-thread batch for discussion D1, which tracks F-01, against `receipt`.
async fn select_thread(store: &Core, receipt: &str) {
    let manifest = serde_json::json!({
        "batchId": "batch", "submissionId": "submission", "generation": 1, "sourceSha": SHA,
        "targetSha": null, "reportReceiptId": receipt, "reportHash": null, "dispositionVersion": 1,
        "model": "model", "effort": "high",
        "observations": [{"id": "observation", "discussionId": "D1", "discussionVersion": "v1",
            "originals": [], "findingIds": ["F-01"], "priorBatches": []}],
    })
    .to_string();
    let receipt = receipt.to_owned();
    store
        .store()
        .write(move |tx| {
            tx.execute_batch(
                "INSERT INTO followup_monitors(review_id,run_id,generation,state,reviewer_id,binding_verified,updated_at_ms)
                 VALUES('review','run',1,'enabled','7',1,0);
                 INSERT INTO followup_threads(review_id,generation,original_note_id,discussion_id,reviewer_id,selected)
                   VALUES('review',1,'9001','D1','7',0);
                 INSERT INTO followup_thread_findings VALUES('review',1,'9001','F-01');
                 INSERT INTO connections(kind,provider,origin,identity_id,identity_label,tenant,fields)
                   VALUES('issue_tracker','tracker','https://tracker.example','reviewer','Reviewer',
                     printf('%036d',0),json_object('email','reviewer@example.com','token_type','scoped'));
                 INSERT INTO scoped_issues(board_id,ticket_key,title,project_key,status_id,status)
                   VALUES(1,'RQ-41','Bound invoice retries','RQ',1,'Open');
                 INSERT INTO scoped_review_issues VALUES('review',1,'RQ-41');",
            )?;
            tx.execute(
                "INSERT INTO followup_batches(batch_id,review_id,run_id,lead_session_key,generation,state,source_sha,
                   base_receipt_id,disposition_version,private_manifest,authority_verified,holds_slot,submission_id,
                   agent_turn_id,first_observed_at_ms,latest_observed_at_ms)
                 VALUES('batch','review','run','agent:lead',1,'executing',?1,?2,1,?3,1,1,'submission','turn-1',0,0)",
                rusqlite::params![SHA, receipt, manifest],
            )?;
            crate::reports::passes::open_for_batch(tx, &"review".parse().unwrap(), "batch", 0)
        })
        .await
        .unwrap();
}

/// The lead assesses F-01 as still present, expecting `revision`.
async fn assess(store: &Core, id: &str, revision: i64) {
    let assessment = FindingAssessment {
        id: FindingId::FIRST,
        expected_revision: RecordRevision::try_from(revision).unwrap(),
        outcome: FindingOutcome {
            conclusion: FindingConclusion::StillPresent,
            reason: "The retry still builds a fresh key.".into(),
            discussion_ids: Vec::new(),
            checked_sha: None,
        },
    };
    store
        .reports()
        .write_record(
            &agent(),
            call(id),
            RecordWrite::SetFindingOutcome(assessment),
        )
        .await
        .unwrap()
        .unwrap();
}

/// The lead files a finding like `fields()` titled `title`, with a proposed comment when
/// `commented`.
async fn file(store: &Core, id: &str, title: &str, commented: bool) {
    let mut fields = fields();
    fields.title = title.into();
    fields.proposed_comment = commented.then(|| "Reuse the stored key.".into());
    let create = RecordWrite::CreateFinding(Box::new(fields));
    store
        .reports()
        .write_record(&agent(), call(id), create)
        .await
        .unwrap()
        .unwrap();
}

/// The lead's `submit_review` with `fullReview`, through the app's closing checks.
async fn finish_full_review(store: &Core, id: &str) -> Result<SubmitReply, Error> {
    let input = SubmitReview {
        verdict: Some(ClosingVerdict::RequestChanges),
        revision: Some(ReportRevision {
            sha: Some(SHA.parse().unwrap()),
            reason: None,
        }),
        full_review: true,
        assessments: Vec::new(),
    };
    submit_review(&store.reports(), &agent(), call(id), input).await
}

/// The lead's `submit_review` with no input, which restates the current version.
async fn restate(store: &Core, id: &str) -> Result<SubmitReply, Error> {
    let input = SubmitReview {
        verdict: None,
        revision: None,
        full_review: false,
        assessments: Vec::new(),
    };
    submit_review(&store.reports(), &agent(), call(id), input).await
}

/// The lead sets F-02's severity, expecting `revision`.
async fn reseverity(store: &Core, id: &str, revision: i64, severity: Severity) {
    let patch = FindingPatch {
        severity: Some(severity),
        ..FindingPatch::default()
    };
    change(store, id, revision, patch).await;
}

/// The lead changes F-02 with `patch`, expecting `revision`.
async fn change(store: &Core, id: &str, revision: i64, patch: FindingPatch) {
    let change = RecordWrite::ChangeFinding {
        id: FindingId::FIRST.next().unwrap(),
        expected_revision: RecordRevision::try_from(revision).unwrap(),
        patch: Box::new(patch),
    };
    store
        .reports()
        .write_record(&agent(), call(id), change)
        .await
        .unwrap()
        .unwrap();
}

/// The finding IDs a full review closed with `id` names as left untouched, in order.
async fn untouched(store: &Core, id: &str) -> Vec<String> {
    let Err(Error::InvalidFields(errors)) = finish_full_review(store, id).await else {
        panic!("a skipped finding is a field error");
    };
    errors
        .iter()
        .map(|error| error.message[..4].to_owned())
        .collect()
}

/// The first page of the run's versions, newest first.
async fn history_page(store: &Core, run: &RunId) -> crate::reports::ReportHistoryRows {
    let limit = PageLimit::new(Some(10)).unwrap();
    let page = store
        .reports()
        .read_history(Actor::local_operator(), run.clone(), None, limit);
    page.await.unwrap().value
}

/// The kinds of the run's versions, oldest first.
async fn versions(store: &Core) -> Vec<String> {
    store
        .store()
        .read(|db| {
            let mut statement = db.prepare(
                "WITH RECURSIVE chain(run_id, receipt_id, depth) AS (
                   SELECT run_id, receipt_id, 0 FROM report_heads
                   UNION ALL SELECT v.run_id, v.parent_receipt_id, c.depth + 1 FROM chain c
                   JOIN report_versions v USING(run_id, receipt_id)
                   WHERE v.parent_receipt_id IS NOT NULL)
                 SELECT v.kind FROM chain c JOIN report_versions v USING(run_id, receipt_id)
                 ORDER BY c.depth DESC",
            )?;
            let kinds = statement.query_map([], |row| row.get(0))?;
            Ok::<_, Error>(kinds.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// Each finding of the current version as the managing findings read returns it: ID, title
/// and whether it has an outcome.
async fn published_findings(store: &Core) -> Vec<(String, String, bool)> {
    let findings = FindingSelection {
        state: FindingState::All,
        kind: None,
        full_text: true,
    };
    let request = ContextRequest {
        receipt: None,
        collection: Collection::Findings,
        findings,
        after: None,
        limit: PageLimit::new(Some(10)).unwrap(),
    };
    let context = store
        .reports()
        .read_findings(Actor::local_operator(), "run".parse().unwrap(), request)
        .await
        .unwrap();
    context
        .value
        .items
        .into_iter()
        .map(
            |(
                PublishedFinding {
                    id, title, outcome, ..
                },
                _,
            )| (id, title, outcome.is_some()),
        )
        .collect()
}

/// The finding a managing search for `query` names on the fixture review, which it lists
/// only when the review matched.
async fn found_by_title(store: &Core, query: &str) -> Option<String> {
    store
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO review_discoveries VALUES('review')",
                [],
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    let page = store
        .queue()
        .management_reviews(
            Actor::local_operator(),
            ManagementFilter::All,
            query.into(),
            0,
            10,
        )
        .await
        .unwrap()
        .value;
    assert_eq!(page.total, page.findings.len() as u64);
    page.findings
        .into_iter()
        .next()
        .map(|found| found.finding_id)
}
