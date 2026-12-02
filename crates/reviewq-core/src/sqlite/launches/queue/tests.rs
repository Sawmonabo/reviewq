use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::api::launch::LaunchState;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::params;

use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::launch::{LaunchDoor, LaunchRecord, LaunchRequest, LaunchStore, QueuedCancel};

const IN_LINE: &str = "00000000-0000-4000-8000-000000000001";
const STARTED: &str = "00000000-0000-4000-8000-000000000002";

fn request(submission: &str, digest: u8) -> LaunchRequest {
    LaunchRequest {
        review: "review".parse().unwrap(),
        submission: submission.parse().unwrap(),
        digest: [digest; 32],
        door: LaunchDoor::Dashboard,
        request: "{}".into(),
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
            }).await.unwrap();
            let operator = Actor::local_operator();
            let key = operator.key();
            store
                .store()
                .write(move |tx| {
                    tx.execute_batch(
                        "INSERT INTO configured_projects VALUES('https://git.example',1);
                         INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
                           VALUES('review','https://git.example',1,7,'billing/api','Retries',printf('%040d',0),'open',0);
                         INSERT INTO runs VALUES('run','review','codex:lead',0);
                         INSERT INTO sessions(session_key,run_id,provider,profile,native_id,cwd,host_activity)
                           VALUES('codex:lead','run','codex',CAST('/codex' AS BLOB),'lead',CAST('/work' AS BLOB),'idle');",
                    )?;
                    // A claim made with a slot: one that never reached Codex, and one whose
                    // run was registered, so its first turn may have been sent.
                    for (id, submission, run) in [
                        ("00000000-0000-4000-8000-0000000000a1", IN_LINE, None),
                        ("00000000-0000-4000-8000-0000000000a2", STARTED, Some("run")),
                    ] {
                        tx.execute(
                            "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                               settings_revision,source_sha,provider,checkout,common_dir,invocation,
                               run_id,session_key,native_id,profile,state,created_at_ms,updated_at_ms)
                             VALUES(?1,?2,?3,'review',?4,1,printf('%040d',0),'codex',x'00',x'00',
                               '{\"kind\":\"custom\",\"prompt\":\"p\"}',?5,?6,?7,?8,'pending',1,1)",
                            params![
                                id,
                                key.as_slice(),
                                submission,
                                [1_u8; 32].as_slice(),
                                run,
                                run.map(|_| "codex:lead"),
                                run.map(|_| "lead"),
                                run.map(|_| b"/codex".as_slice()),
                            ],
                        )?;
                    }
                    Ok::<_, Error>(())
                })
                .await
                .unwrap();
            let entered = store
                .queue_launch(operator.clone(), request(IN_LINE, 1))
                .await
                .unwrap();
            let again = store
                .queue_launch(operator.clone(), request(IN_LINE, 1))
                .await
                .unwrap();
            assert_eq!(again, entered);
            let other = store.queue_launch(operator.clone(), request(IN_LINE, 2)).await;
            assert!(matches!(other, Err(Error::Conflict)));
            store
                .queue_launch(operator.clone(), request(STARTED, 1))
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
            let repeat = store.queue_launch(operator.clone(), request(IN_LINE, 1)).await;
            assert!(matches!(repeat, Err(Error::Conflict)));
        });
}
