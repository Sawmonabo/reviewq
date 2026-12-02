//! The draft's record writes, passes and publishing, on a store opened in a temporary folder.

use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::api::reports::{
    FindingBasisKind, FindingKind, NoteSection, PassKind, PassState, Severity,
};
use reviewq_protocol::ids::FindingId;
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_utils::fs::AbsolutePath;

use crate::reports::rules::{Settlement, settle};
use crate::reports::{
    CallBinding, DraftEntries, DraftRead, DraftSelection, FindingBasis, FindingDetails,
    FindingFields, FindingLocation, FindingPatch, HostSession, NoteKey, NoteWrite, RecordField,
    RecordReceipt, RecordWrite, WriteRefusal,
};
use crate::{Core, Error};

mod companion;
mod publishing;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn run(test: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(test);
}

/// Opens the store and, on a fresh database, registers one Claude lead on one review.
async fn open(path: AbsolutePath) -> Core {
    let store = Core::open(crate::Options {
        database: path,
        cursor_key: [0; 32],
    })
    .await
    .unwrap();
    store
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT OR IGNORE INTO settings_projects VALUES('https://git.example',1);
                 INSERT OR IGNORE INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
                   VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);
                 INSERT OR IGNORE INTO runs VALUES('run','review','claude:lead',0);
                 INSERT OR IGNORE INTO sessions(session_key,run_id,provider,profile,native_id,cwd,host_activity)
                   VALUES('claude:lead','run','claude',CAST('/claude' AS BLOB),'lead',CAST('/work' AS BLOB),'idle');",
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    store
}

fn lead() -> HostSession {
    HostSession::Claude {
        session: "claude:lead".parse().unwrap(),
        agent: None,
    }
}

fn call(id: &str) -> CallBinding {
    CallBinding {
        session: lead(),
        call_id: id.into(),
        turn: Some("turn-1".parse().unwrap()),
    }
}

fn short() -> DraftRead {
    DraftRead {
        selection: DraftSelection::Short,
        after: None,
    }
}

fn fields() -> FindingFields {
    FindingFields {
        title: "Retry writes the same invoice twice".into(),
        severity: Severity::P1,
        blocking: true,
        kind: FindingKind::Functional,
        category: None,
        body: FindingDetails {
            locations: vec![FindingLocation {
                path: "src/invoices.rs".into(),
                line: Some(74),
            }],
            issue: "The retry builds a fresh idempotency key after the first insert commits."
                .into(),
            consequence: "A lost acknowledgement creates a duplicate invoice.".into(),
            evidence: FindingBasis {
                kind: FindingBasisKind::Observed,
                text: "Replaying the request after a dropped reply inserted two rows.".into(),
            },
            proposed_comment: None,
            reply_to_note: None,
            details: None,
        },
    }
}

/// The settle read's `lead_idle` for each candidate run.
async fn lead_idle(store: &Core) -> Vec<bool> {
    let candidates = store.reports().runs_to_settle().await.unwrap();
    candidates.iter().map(|run| run.facts.lead_idle).collect()
}

/// Stores the lead's observed activity, or `None` for unknown, as the host adapters do.
async fn activity(store: &Core, phase: impl Into<Option<&'static str>>) {
    let phase = phase.into();
    store
        .store()
        .write(move |tx| crate::sqlite::hosts::record_activity(tx, "claude:lead", phase, false))
        .await
        .unwrap();
}

/// The lead files a short note in each of `sections`, a flow note with its Mermaid diagram.
async fn file_notes(store: &Core, sections: &[NoteSection]) {
    for &section in sections {
        let body = match section {
            NoteSection::Flow => {
                "```mermaid\nflowchart LR\n  Retry --> Store\n```\n\nA retry reads the stored key."
            }
            _ => "Retries reuse the first key.",
        };
        let note = NoteWrite {
            key: NoteKey::fixed(section).unwrap(),
            body: body.into(),
            expected_revision: None,
        };
        let write = RecordWrite::WriteNote(note);
        let id = format!("note-{section}");
        store
            .reports()
            .write_record(call(&id), write)
            .await
            .unwrap()
            .unwrap();
    }
}

/// How a pass holds, reopens and settles as the lead's activity changes.
#[test]
fn pass_hold_and_start_follow_lead_activity() {
    run(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("passes.sqlite3")).unwrap();
        let store = open(path).await;

        // The lead was seen working before its launch's pass opened, so the pass has started
        // and settles once the lead is idle.
        activity(&store, "working").await;
        store
            .store()
            .write(|tx| {
                tx.execute(
                    "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                       settings_revision,source_sha,provider,checkout,common_dir,invocation,profile,
                       native_id,run_id,session_key,state,created_at_ms,updated_at_ms)
                     VALUES('launch',zeroblob(32),'launch','review',zeroblob(32),0,?1,'claude',
                       CAST('/work' AS BLOB),CAST('/work' AS BLOB),'{}',CAST('/claude' AS BLOB),'lead',
                       'run','claude:lead','confirmed',0,0)",
                    [SHA],
                )?;
                crate::sqlite::report_drafts::passes::open_for_launch(tx, "launch", 0)
            })
            .await
            .unwrap();
        // A lead whose activity is unknown, as for a Codex thread running in another
        // process, does not settle; the same lead stored idle does.
        activity(&store, None).await;
        assert_eq!(settlements(&store).await, [Settlement::Nothing]);
        activity(&store, "idle").await;
        assert_eq!(settlements(&store).await, [Settlement::Unfinished]);

        // A hold made before the host reported its turn as working survives the host's first
        // sight of that turn, and reopens when the next turn starts without any call.
        store
            .reports()
            .hold_pass(call("ask"), "Which branch is the base?".into())
            .await
            .unwrap()
            .unwrap();
        let state = async || {
            let page = store.reports().draft_page(lead(), short()).await.unwrap();
            page.pass.map(|pass| (pass.state, pass.question))
        };
        // The question is read back while the pass waits and kept once it reopens, so what
        // the pass owes can name it.
        let question = || Some("Which branch is the base?".to_owned());
        let waiting = Some((PassState::Waiting, question()));
        activity(&store, "working").await;
        assert_eq!(state().await, waiting);
        activity(&store, "idle").await;
        assert_eq!(state().await, waiting);
        // Losing and regaining sight of the idle lead is no new turn.
        activity(&store, None).await;
        activity(&store, "idle").await;
        assert_eq!(state().await, waiting);
        activity(&store, "working").await;
        assert_eq!(state().await, Some((PassState::Open, question())));

        // The lead's own record write proves its turn is running, so an idle state stored
        // before it is stale: the run settles only once the host reports the lead idle again.
        activity(&store, "idle").await;
        store
            .reports()
            .write_record(call("file"), RecordWrite::CreateFinding(Box::new(fields())))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settlements(&store).await, [Settlement::Nothing]);
        activity(&store, "idle").await;
        assert_eq!(settlements(&store).await, [Settlement::Unfinished]);
        store.close().await.unwrap();
    });
}

/// What settling does for each candidate run.
async fn settlements(store: &Core) -> Vec<Settlement> {
    let candidates = store.reports().runs_to_settle().await.unwrap();
    candidates.iter().map(|run| settle(run.facts)).collect()
}

/// The lead's record writes: replays, revisions and the reply a comment names.
#[test]
fn draft_writes_are_idempotent() {
    run(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("reports.sqlite3")).unwrap();
        let store = open(path.clone()).await;
        let first = store
            .reports()
            .write_record(call("file"), RecordWrite::CreateFinding(Box::new(fields())))
            .await
            .unwrap()
            .unwrap();
        let replayed = store
            .reports()
            .write_record(call("file"), RecordWrite::CreateFinding(Box::new(fields())))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replayed, first);
        let equal = store
            .reports()
            .write_record(
                call("file-again"),
                RecordWrite::CreateFinding(Box::new(fields())),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(equal.receipt, first.receipt);
        let id = FindingId::FIRST;
        // A comment and the note it replies to save in one call, a change of the note alone
        // makes a revision, and removing the comment removes the note.
        let reply = |note: &str| FindingPatch {
            reply_to_note: Some(Some(note.into())),
            ..FindingPatch::default()
        };
        let write = |name: &'static str, at: RecordRevision, patch| {
            store.reports().write_record(call(name), change(at, patch))
        };
        let commented = FindingPatch {
            proposed_comment: Some(Some("Reuse the stored key.".into())),
            ..reply("9001")
        };
        let second = RecordRevision::FIRST.next().unwrap();
        let third = second.next().unwrap();
        for (name, at, patch) in [
            ("comment", RecordRevision::FIRST, commented),
            ("reply", second, reply("9002")),
        ] {
            let changed = write(name, at, patch).await.unwrap().unwrap();
            let next = at.next().unwrap();
            assert!(
                matches!(changed.receipt, RecordReceipt::Finding { revision, .. } if revision == next)
            );
        }
        let reseverity = FindingPatch {
            severity: Some(Severity::P2),
            ..FindingPatch::default()
        };
        let stale = write("stale", second, reseverity).await.unwrap();
        assert_eq!(
            stale,
            Err(WriteRefusal::StaleRevision {
                current: third,
                changed: vec![RecordField::ReplyToNote],
            })
        );
        let uncomment = FindingPatch {
            proposed_comment: Some(None),
            ..FindingPatch::default()
        };
        write("uncomment", third, uncomment).await.unwrap().unwrap();
        let fourth = third.next().unwrap();
        let alone = write("alone", fourth, reply("9003")).await.unwrap();
        assert_eq!(alone, Err(WriteRefusal::ReplyWithoutComment));
        // A new finding that names a note but has no comment is refused the same way, before
        // the schema's check, and saves nothing: the short read below lists F-01 alone.
        let mut orphan = fields();
        orphan.title = "Refund skips the account lock".into();
        orphan.body.reply_to_note = Some("9001".into());
        let create = RecordWrite::CreateFinding(Box::new(orphan));
        let orphan = store
            .reports()
            .write_record(call("orphan"), create)
            .await
            .unwrap();
        assert_eq!(orphan, Err(WriteRefusal::ReplyWithoutComment));
        let full = DraftRead {
            selection: DraftSelection::Findings(vec![id]),
            after: None,
        };
        let DraftEntries::Full { findings, .. } = store
            .reports()
            .draft_page(lead(), full)
            .await
            .unwrap()
            .entries
        else {
            panic!("a read by ID returns records");
        };
        let body = &findings[0].fields.body;
        assert_eq!(
            (&body.proposed_comment, &body.reply_to_note),
            (&None, &None)
        );
        file_notes(&store, &[NoteSection::Summary]).await;
        store.close().await.unwrap();

        let store = open(path).await;
        let page = store.reports().draft_page(lead(), short()).await.unwrap();
        let DraftEntries::Short { findings, notes } = page.entries else {
            panic!("a short read returns lines");
        };
        assert_eq!(
            findings
                .iter()
                .map(|line| (line.id, line.revision))
                .collect::<Vec<_>>(),
            [(id, fourth)]
        );
        assert_eq!(notes.len(), 1);
        assert_eq!(page.pass.map(|pass| pass.kind), Some(PassKind::FullReview));
        store.close().await.unwrap();
    });
}

/// A Codex call is bound by its thread alone, with no credential of its own: the thread that
/// leads a run of a configured project files in that run. A thread two profiles registered
/// cannot be told apart, so its call is refused.
#[test]
fn a_codex_call_binds_by_its_thread() {
    run(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("reports.sqlite3")).unwrap();
        let store = open(path).await;
        let lead = |run: &str, profile: &str| {
            format!(
                "INSERT INTO runs VALUES('{run}','review','codex:{run}',0);
                 INSERT INTO sessions(session_key,run_id,provider,profile,native_id,cwd,host_activity)
                   VALUES('codex:{run}','{run}','codex',CAST('{profile}' AS BLOB),'thread',CAST('/work' AS BLOB),'idle');"
            )
        };
        let register = |sql: String| {
            store.store().write(move |tx| {
                tx.execute_batch(&sql)?;
                Ok::<_, Error>(())
            })
        };
        let call = |id: &str| CallBinding {
            session: HostSession::Codex {
                thread: "thread".parse().unwrap(),
                parent: None,
            },
            call_id: id.into(),
            turn: Some("turn-1".parse().unwrap()),
        };
        let file = |id: &'static str| {
            store
                .reports()
                .write_record(call(id), RecordWrite::CreateFinding(Box::new(fields())))
        };
        register(lead("codex-run", "/codex")).await.unwrap();
        let filed = file("codex-file").await.unwrap().unwrap();
        assert_eq!(filed.run, "codex-run".parse().unwrap());
        register(lead("other-run", "/other-codex")).await.unwrap();
        assert!(matches!(file("codex-again").await, Err(Error::Forbidden)));
        store.close().await.unwrap();
    });
}

fn change(expected: RecordRevision, patch: FindingPatch) -> RecordWrite {
    RecordWrite::ChangeFinding {
        id: FindingId::FIRST,
        expected_revision: expected,
        patch: Box::new(patch),
    }
}
