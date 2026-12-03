use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::ids::DeliveryId;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::params;
use tokio::sync::oneshot;

use super::{LaunchAsk, LaunchRead, LaunchRow, receipt_by_id};
use crate::actor::Actor;
use crate::launch::progress::LaunchVerdict;
use crate::sessions::{Arrival, ArrivedCause, ArrivedInput, NextRead, SettleRead};
use crate::settling::Next;
use crate::{Core, Error};

const ATTEMPT: &str = "00000000-0000-4000-8000-0000000000b1";

/// A launch whose first turn the agent's record did not show yet stays pending, which the
/// card reads as **Starting**, and is read again from where the search of the record got, kept
/// with the attempt so a restart goes on from there. The read that finds the turn confirms the
/// attempt with its input and opens the review pass in the same write, which the card reads as
/// **Running**, and the launch task waiting for it is told.
#[tokio::test]
async fn a_launch_whose_turn_shows_late_stays_starting_then_runs_with_its_pass() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let core = Core::open(crate::Options {
        database: AbsolutePath::from_canonical(temp.path().join("q.sqlite3")).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: &[],
    })
    .await
    .unwrap();
    let key = Actor::local_operator().key();
    core.store()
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
            tx.execute(
                "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                   settings_revision,source_sha,provider,needs_turn,checkout,common_dir,
                   invocation,run_id,agent_id,agent_home,state,created_at_ms,updated_at_ms)
                 VALUES(?1,?2,?1,'review',?3,1,printf('%040d',0),'agent',1,x'00',x'00',
                   '{\"kind\":\"custom\",\"prompt\":\"p\"}','run','lead',CAST('/agent' AS BLOB),
                   'pending',1,1)",
                params![ATTEMPT, key.as_slice(), [1_u8; 32].as_slice()],
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    let id: DeliveryId = ATTEMPT.parse().unwrap();
    let state = || {
        let id = id.clone();
        core.store()
            .read(move |db| Ok::<_, Error>(receipt_by_id(db, &id)?.state))
    };
    let row = |verdict| {
        Box::new(LaunchRow {
            id: id.clone(),
            ask: LaunchAsk::Rule(Box::new(SettleRead {
                turn: None,
                server: None,
                watching: false,
                latest_only: false,
                written_at_ms: None,
                next: NextRead::default(),
            })),
            known: None,
            verdict,
            only_confirms: false,
        })
    };
    let turn: reviewq_protocol::ids::TurnId = "turn-1".parse().unwrap();

    let (waiting, verdict) = oneshot::channel();
    let place = NextRead {
        reply: None,
        head: Some("turn-9".to_owned()),
        cursor: Some("older".to_owned()),
        part: None,
        items: None,
        page: None,
        complete: false,
    };
    let shown = LaunchRead::Arrival(
        Arrival::Pending {
            turn: Some(turn.clone()),
        },
        Box::new(place),
    );
    let Next::Again(_) = row(None).record(core.clone(), shown).await else {
        panic!("a first turn the record does not show yet settled the launch");
    };
    assert_eq!(state().await.unwrap(), LaunchState::Pending);
    let kept: (String, String, String) = core
        .store()
        .read(|db| {
            Ok::<_, Error>(db.query_row(
                "SELECT turn_id, read_head, read_cursor FROM launch_attempts WHERE id=?1",
                [ATTEMPT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(kept, ("turn-1".into(), "turn-9".into(), "older".into()));

    let input = ArrivedInput {
        turn_id: turn,
        entry_id: Some("input-1".parse().unwrap()),
    };
    let arrived = LaunchRead::Arrival(
        Arrival::Arrived {
            input,
            cause: ArrivedCause::Item,
        },
        Box::default(),
    );
    let Next::Settled = row(Some(waiting)).record(core.clone(), arrived).await else {
        panic!("the read that shows the first turn left the launch open");
    };
    assert_eq!(state().await.unwrap(), LaunchState::Confirmed);
    let Ok(LaunchVerdict::Ended(receipt)) = verdict.await else {
        panic!("the waiting launch task was not told its end");
    };
    assert_eq!(receipt.value.state, LaunchState::Confirmed);
    let passes: i64 = core
        .store()
        .read(|db| {
            Ok::<_, Error>(db.query_row(
                "SELECT count(*) FROM review_passes WHERE run_id='run' AND state='open'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(passes, 1);
}
