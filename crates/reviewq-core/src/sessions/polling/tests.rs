//! The turn the plugin reported for a hand-over's own prompt stays known after the person's
//! later prompt is the latest one. A hand-over an earlier plugin reported `uncertain` is still
//! being delivered under its lease after the schema step, and due, so the next offer reads it.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::Connection;

use super::{LeaseOffer, record_prompt_turn, row_arrival};
use crate::rows::parse;
use crate::sessions::arrival::{Arrival, ArrivedInput};
use crate::sessions::{SCHEMA, lead_for_run};
use crate::{Core, Error, Options};

/// Two messages an earlier plugin reported `uncertain`, neither with a sent fence: the first
/// under its session's authorized lease of the same fence, the second under one of an earlier
/// fence. Each is due far ahead, as a claim left it.
const UNCERTAIN: &str = "INSERT INTO messages(message_id,actor_key,operation,submission_id,run_id,
      session_key,purpose,body,state,created_at_ms,updated_at_ms)
      VALUES('00000000-0000-4000-8000-000000000001',zeroblob(32),'send','one','run','agent:a',
      'user','a','uncertain',0,0),
      ('00000000-0000-4000-8000-000000000002',zeroblob(32),'send','two','run','agent:b','user','b',
      'uncertain',0,0);
    INSERT INTO outbox(delivery_id,fence,due_at_ms,retry_count)
      VALUES('00000000-0000-4000-8000-000000000001',3,9999999999999,5),
      ('00000000-0000-4000-8000-000000000002',3,9999999999999,5);
    INSERT INTO polling_leases(delivery_id,session_key,fence,generation,state,anchor_generation,
      anchor_offset,anchor_digest)
      VALUES('00000000-0000-4000-8000-000000000001','agent:a',3,printf('%032d',0),'authorized',
      printf('%064d',0),7,zeroblob(32)),
      ('00000000-0000-4000-8000-000000000002','agent:b',2,printf('%032d',0),'authorized',
      printf('%064d',0),7,zeroblob(32));";

const SEED: &str = "INSERT INTO settings_projects VALUES('https://git.example',1);
    INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
      VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);
    INSERT INTO runs VALUES('run','review','agent:lead',0);
    INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
      delivery,reports_presence,run_activity_holds_messages)
      VALUES('agent:lead','run','agent',CAST('/agent' AS BLOB),'lead',CAST('/work' AS BLOB),'idle',
      'polling',1,0);
    INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,latest_user_item_id,
      latest_user_turn_id) VALUES('agent:lead',printf('%032d',0),1,1000,'prompt-person','turn-person');
    INSERT INTO messages(message_id,submission_id,run_id,session_key,purpose,body,state,
      created_at_ms,updated_at_ms)
      VALUES('00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000001','run',
      'agent:lead','user','hello','dispatching',0,0);
    INSERT INTO polling_leases(delivery_id,session_key,fence,generation,state,anchor_generation,
      anchor_offset,anchor_digest)
      VALUES('00000000-0000-4000-8000-000000000002','agent:lead',1,printf('%032d',0),'authorized',
      printf('%064d',0),7,zeroblob(32));";

#[tokio::test]
async fn a_later_prompt_keeps_the_turn_of_the_hand_over() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
    let core = Core::open(Options {
        database: AbsolutePath::from_canonical(folder.path().join("reviewq.sqlite3")).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: &[],
    })
    .await
    .unwrap();
    let arrival = core.store().write(|tx| {
        tx.execute_batch(SEED)?;
        let session = parse("agent:lead")?;
        // The plugin reports the hand-over's prompt in its turn, then the person's own.
        let (ours, person) = (parse("prompt-ours")?, parse("prompt-person")?);
        record_prompt_turn(tx, &session, &ours, &parse("turn-ours")?)?;
        record_prompt_turn(tx, &session, &person, &parse("turn-person")?)?;
        let lead = lead_for_run(tx, &parse("run")?)?.ok_or(Error::NotFound)?;
        let offer = LeaseOffer {
            id: parse("00000000-0000-4000-8000-000000000002")?,
            fence: 1_i64.try_into().map_err(|_| Error::Internal)?,
            generation: "0".repeat(32),
        };
        let input = ArrivedInput {
            turn_id: parse("prompt-ours")?,
            entry_id: Some(ours),
        };
        row_arrival(tx, &lead, &offer, input, false)
    });
    let arrival = arrival.await.unwrap();
    assert!(matches!(
        arrival,
        Some(Arrival::Arrived { input, .. }) if input.turn_id.as_str() == "turn-ours"
    ));
}

#[test]
fn an_uncertain_hand_over_stays_delivered_under_its_lease() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA legacy_alter_table=ON;")
        .unwrap();
    db.execute_batch(SCHEMA.steps[0]).unwrap();
    db.execute_batch(UNCERTAIN).unwrap();
    db.execute_batch(SCHEMA.steps[1]).unwrap();
    let now = unix_millis().unwrap();
    let mut rows = db
        .prepare(
            "SELECT m.state, o.claim_kind, o.due_at_ms<=?1, c.state FROM messages m
             JOIN outbox o ON o.delivery_id=m.message_id
             JOIN polling_leases c ON c.delivery_id=m.message_id ORDER BY m.message_id",
        )
        .unwrap();
    let rows = rows
        .query_map([now], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<(String, Option<String>, bool, String)>>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (
                "dispatching".into(),
                Some("dispatch".into()),
                true,
                "authorized".into()
            ),
            ("queued".into(), None, true, "dropped".into()),
        ]
    );
}
