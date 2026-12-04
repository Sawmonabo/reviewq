use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use reviewq_utils::fs::AbsolutePath;
use rusqlite::params;

use crate::{Core, Error};

/// Fifty stops of an agent without a job, whose agent nothing can reach, each stay one open row
/// and one row of the settling task, read at its pace, with nothing else growing: no stored
/// row changes and no row is handed over twice (measurement 9).
#[tokio::test]
async fn fifty_stops_an_agent_cannot_answer_stay_one_row_each() {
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
    core.store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO settings_projects VALUES('https://git.example',1);
                 INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
                   VALUES('review','https://git.example',1,7,'billing/api','Retries',printf('%040d',0),'open',0);
                 INSERT INTO runs VALUES('run','review','agent:lead',0);
                 INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
                   delivery,reports_presence,run_activity_holds_messages)
                   VALUES('agent:lead','run','agent',CAST('/agent' AS BLOB),'lead',CAST('/work' AS BLOB),
                   'working','direct',0,1);",
            )?;
            for turn in 0..50 {
                tx.execute(
                    "INSERT INTO interrupts(run_id,lead_session_key,agent_turn_id,state,check_at_ms)
                     VALUES('run','agent:lead',?1,'reserved',0)",
                    params![format!("turn-{turn}")],
                )?;
            }
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(crate::settling::run(core.clone(), stopping));
    // The first read at once, then paced reads at 1 and 3 seconds; a pass in flight holds its
    // rows out of the list, so the list is read until it holds them all.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let reads = loop {
        let reads = core.0.settling.reads();
        if reads.len() == 50 && reads.iter().all(|reads| *reads >= 3) {
            break reads;
        }
        assert!(tokio::time::Instant::now() < deadline, "{reads:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    stop.send(true).unwrap();
    task.await.unwrap();
    assert!(reads.iter().all(|reads| *reads <= 4), "{reads:?}");
    let open: i64 = core
        .store()
        .read(|db| {
            Ok::<_, Error>(db.query_row(
                "SELECT count(*) FROM interrupts WHERE state='reserved' AND check_at_ms=0",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(open, 50);
}

/// A session listed for its open stop stays listed when a report that read the list before the
/// session was added again lets it go after: the add may be of a stop written after the report's
/// statement. With no add between, the report lets it go.
#[test]
fn a_session_added_while_a_report_runs_stays_listed() {
    let stops = super::OpenStops::new();
    let session: reviewq_protocol::ids::SessionKey = "agent:lead".parse().unwrap();
    stops.add(session.clone());
    let read = stops.holds(&session).unwrap();
    stops.add(session.clone());
    stops.remove(&session, read);
    assert!(stops.holds(&session).is_some());
    let read = stops.holds(&session).unwrap();
    stops.remove(&session, read);
    assert!(stops.holds(&session).is_none());
}
