//! A message sent into a turn Codex no longer holds, as after a rollback, ends rejected without
//! proof at its next read, and the session's next message, which waited behind it, is sent; a
//! stop of that turn ends rejected at its first check, in a conversation of any length. A
//! lost `turn/start` reply reads only the turns since the write, and reads again a turn Codex
//! refused while it ran. A page too large for the connection is asked again smaller, and a
//! single item too large is read past from the turn's end.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use reviewq_core::actor::Actor;
use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::provider::AgentProvider;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptState};
use reviewq_core::sessions::{DeliveryState, MessageBody, deliver_one, lead_for_run};
use reviewq_core::{Core, Error, Options};
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{DeliveryId, ProviderId};
use reviewq_utils::fs::AbsolutePath;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use crate::providers::absent_agents;
use crate::providers::codex::Codex;
use crate::providers::codex::descriptor::DESCRIPTOR;

const THREAD: &str = "00000000-0000-4000-8000-000000000001";
const SEED: &str = "INSERT INTO settings_projects VALUES('https://git.example',1);
    INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
      VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);
    INSERT INTO runs VALUES('run','review','codex:lead',0);";

/// Codex's replies over its control socket: the conversation is idle and has no end of older
/// turns. The newest was cut off by a crash and has no end time; while it runs, Codex refuses
/// its items, and once it ended they hold `input`'s delivery, if any. The next ended in 2100,
/// after any write, and its one tool call's output is 3 MiB, past the 2 MiB a reply may carry;
/// each older turn ended at the start of 1970. Codex refuses the turn a rollback removed with an
/// internal error. Three earlier turns hold agent messages: `turn-wide` sixty of 40 KiB,
/// `turn-huge` one of 3 MiB and then `input`'s delivery, and `turn-split` one of 3 MiB, a short
/// one and another of 3 MiB.
struct Script {
    home: std::path::PathBuf,
    executable: std::path::PathBuf,
    seen: Arc<Seen>,
    server: tokio::task::JoinHandle<()>,
}

/// What the script was asked, and what the test sets for its replies.
#[derive(Default)]
struct Seen {
    /// The delivery ID of each `turn/start`.
    started: Mutex<Vec<Value>>,
    turn_reads: AtomicUsize,
    /// The page size of each read of `turn-wide`, `turn-huge` and `turn-split`.
    limits: Mutex<Vec<u64>>,
    /// The delivery ID the input in `turn-0` and `turn-huge` carries.
    input: Mutex<Option<String>>,
    /// Whether `turn-0` runs.
    running: AtomicBool,
}

impl Script {
    fn serve(root: &std::path::Path) -> Self {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let home = root.canonicalize().unwrap();
        let socket = home.join("control.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let executable = home.join("discover-codex");
        let found = json!({"status":"running","socketPath":socket,"appServerVersion":"synthetic"});
        fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\\n' '{found}'\n"),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let seen = Arc::new(Seen::default());
        let (asked, server_home) = (seen.clone(), home.clone());
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (home, seen) = (server_home.clone(), asked.clone());
                tokio::spawn(async move {
                    let mut ws = accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(request))) = ws.next().await {
                        let request: Value = serde_json::from_str(&request).unwrap();
                        let Some(reply) = answer(&request, &home, &seen) else {
                            continue;
                        };
                        let reply = match reply {
                            Ok(result) => json!({"id":request["id"],"result":result}),
                            Err(error) => json!({"id":request["id"],"error":error}),
                        };
                        // A reply over the limit ends the connection at ReviewQ's end.
                        if ws
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        Self {
            home,
            executable,
            seen,
            server,
        }
    }

    fn codex(&self) -> Codex {
        let mut codex = Codex::new(self.executable.clone(), self.home.clone(), None).unwrap();
        codex.restore_grace = std::time::Duration::ZERO;
        codex
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn a_message_in_a_turn_codex_no_longer_holds_ends_and_the_next_is_sent() {
    let root = tempfile::tempdir().unwrap();
    let script = Script::serve(root.path());
    let core = open(&script.home, script.codex()).await;
    let agent = ProviderId::from_static(DESCRIPTOR.id);
    // The first message was sent into a turn that has since been rolled back; the second
    // waits behind it.
    let first = send(&core, "00000000-0000-4000-8000-0000000000a1").await;
    let second = send(&core, "00000000-0000-4000-8000-0000000000a2").await;
    let sessions = core.sessions();
    // A Codex without the item read says nothing of the turn: the message stays as it is.
    sent(&core, &first, "'turn-no-item-read'").await;
    let candidates = sessions.recoverable_deliveries(&agent, None, 4);
    let candidate = candidates.await.unwrap().into_iter().next().unwrap();
    let _ = deliver_one(core.clone(), agent.clone(), candidate).await;
    assert_eq!(state(&core, &first).await, "dispatching");
    sent(&core, &first, "'turn-rolled-back'").await;
    let candidates = sessions.recoverable_deliveries(&agent, None, 4);
    let candidates = candidates.await.unwrap();
    assert_eq!(candidates.len(), 1);
    let candidate = candidates.into_iter().next().unwrap();
    assert_eq!(candidate.cursor.delivery_id, first);
    let written = deliver_one(core.clone(), agent.clone(), candidate).await;
    assert!(written.unwrap().is_none());
    assert_eq!(state(&core, &first).await, "rejected");

    let candidates = sessions.recoverable_deliveries(&agent, None, 4);
    let candidate = candidates
        .await
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.cursor.delivery_id == second)
        .unwrap();
    assert_eq!(candidate.state, DeliveryState::Queued);
    let written = deliver_one(core.clone(), agent.clone(), candidate)
        .await
        .unwrap();
    written.unwrap().settle().await.unwrap();
    assert_eq!(
        *script.seen.started.lock().unwrap(),
        [json!(second.as_str())]
    );
    assert_eq!(state(&core, &second).await, "dispatching");

    // A stop of the turn the rollback removed, in a conversation whose turns never end, ends
    // `rejected` at its first check after two reads of the turns: the newest, and one page.
    let read = core.store().read(|db| {
        let run = "run".parse().unwrap();
        let lead = lead_for_run(db, &run)?.unwrap();
        let actor = Actor::local_operator();
        let key = lead.session_key().clone();
        let session = reviewq_core::transcripts::session::load(db, &actor, run, key)?;
        Ok::<_, Error>((lead, session))
    });
    let (lead, session) = read.await.unwrap();
    let claim = InterruptClaim {
        target: lead,
        job: None,
        turn: "turn-rolled-back".parse().unwrap(),
        state: InterruptState::Reserved,
        acquired: false,
        cursor: EventCursor::ZERO,
        generation: None,
    };
    let codex = core.providers().unwrap().agents().get(&agent).unwrap();
    let before = script.seen.turn_reads.load(Ordering::Relaxed);
    let check = codex.provider.interrupts().settle_interrupt(claim, session);
    assert_eq!(check.await.unwrap(), Some(InterruptState::Rejected));
    assert_eq!(script.seen.turn_reads.load(Ordering::Relaxed) - before, 2);
}

/// A `turn/start` whose reply was lost, in a conversation with no end of older turns: the
/// search reads the newest turn, which has no end time, once and goes on; it reads the turn
/// that ended after the write, without its tool's 3 MiB output, and stops at the next, which
/// ended before it. In the first look each read takes one page, so the search goes on from the
/// place kept with the message, as after a restart, and the message ends without proof at the
/// fifth read. A second message's new turn, newest and running, is refused at its first page:
/// the walk waits on it, and once the turn ended, it reads it again and finds the input.
#[tokio::test]
async fn a_lost_start_reply_reads_only_the_turns_since_the_write() {
    let root = tempfile::tempdir().unwrap();
    let script = Script::serve(root.path());
    let core = open(&script.home, script.codex()).await;
    let message = send(&core, "00000000-0000-4000-8000-0000000000a1").await;
    sent(&core, &message, "NULL").await;
    let mut reads = 0;
    while state(&core, &message).await == "dispatching" && reads < 8 {
        reads += 1;
        read(&core, &message).await;
    }
    assert_eq!(state(&core, &message).await, "rejected");
    assert_eq!(
        (reads, script.seen.turn_reads.load(Ordering::Relaxed)),
        (5, 3)
    );

    let second = send(&core, "00000000-0000-4000-8000-0000000000a2").await;
    *script.seen.input.lock().unwrap() = Some(second.to_string());
    script.seen.running.store(true, Ordering::Relaxed);
    sent(&core, &second, "NULL").await;
    // The first read lists the new turn; the second is refused its first page.
    read(&core, &second).await;
    read(&core, &second).await;
    assert_eq!(state(&core, &second).await, "dispatching");
    script.seen.running.store(false, Ordering::Relaxed);
    read(&core, &second).await;
    assert_eq!(state(&core, &second).await, "started");
}

/// A message in a known turn whose page of items is too large for the connection: each break
/// halves the next page, so `turn-wide` is read in pages of 32 after one break. `turn-huge`'s
/// first item is too large at any size, so after seven breaks, at 64 down to one item, its read
/// goes on from the turn's end, which breaks six times more and finds the input after that
/// item. `turn-split` stops at its second huge item from the end as well: what lies between is
/// not read, so its message, which Codex answered with an error, is rejected without proof, not
/// sent again, and a later read of it asks nothing.
#[tokio::test]
async fn a_page_too_large_is_asked_again_smaller_and_a_single_item_is_read_past_from_the_end() {
    let root = tempfile::tempdir().unwrap();
    let script = Script::serve(root.path());
    let core = open(&script.home, script.codex()).await;
    let halving = [64, 32, 16, 8, 4, 2, 1];
    // The page sizes asked, the reads and the end: the last read of `turn-split` asks nothing.
    for (submission, turn, pages, read_count, end) in [
        (
            "00000000-0000-4000-8000-0000000000a1",
            "'turn-wide'",
            vec![64, 32, 32],
            3,
            "rejected",
        ),
        (
            "00000000-0000-4000-8000-0000000000a2",
            "'turn-huge'",
            [halving, halving].concat(),
            14,
            "started",
        ),
        (
            "00000000-0000-4000-8000-0000000000a3",
            "'turn-split'",
            [halving, halving].concat(),
            15,
            "rejected",
        ),
    ] {
        script.seen.limits.lock().unwrap().clear();
        let message = send(&core, submission).await;
        *script.seen.input.lock().unwrap() = Some(message.to_string());
        sent(&core, &message, turn).await;
        let id = message.to_string();
        let replied = core.store().write(move |tx| {
            Ok::<_, Error>(tx.execute(
                "UPDATE outbox SET reply_code=-32603 WHERE delivery_id=?1 AND turn_id='turn-split'",
                [&id],
            )?)
        });
        replied.await.unwrap();
        let mut reads = 0;
        while state(&core, &message).await == "dispatching" && reads < 20 {
            reads += 1;
            read(&core, &message).await;
        }
        assert_eq!(state(&core, &message).await, end);
        assert_eq!(*script.seen.limits.lock().unwrap(), pages);
        assert_eq!(reads, read_count);
    }
    let watched = delivery_of(&core, "00000000-0000-4000-8000-0000000000a3").await;
    read(&core, &watched).await;
    assert_eq!(script.seen.limits.lock().unwrap().len(), 14);
}

/// Codex's reply to `request`, or `None` for a notification.
fn answer(request: &Value, home: &std::path::Path, seen: &Seen) -> Option<Result<Value, Value>> {
    let params = &request["params"];
    Some(match request["method"].as_str().unwrap() {
        "initialized" => return None,
        "initialize" => Ok(json!({"codexHome":home})),
        "thread/read" => Ok(json!({"thread":{"id":THREAD,"cwd":home,"status":{"type":"idle"}}})),
        "thread/turns/list" => {
            seen.turn_reads.fetch_add(1, Ordering::Relaxed);
            let older = params["cursor"]
                .as_str()
                .and_then(|cursor| cursor.strip_prefix("older-"))
                .map_or(0, |count| count.parse::<u64>().unwrap() + 1);
            let (status, ended) = match older {
                0 if seen.running.load(Ordering::Relaxed) => ("inProgress", Value::Null),
                0 => ("interrupted", Value::Null),
                1 => ("completed", json!(4_102_444_800_u64)),
                _ => ("completed", json!(1)),
            };
            Ok(
                json!({"data":[{"id":format!("turn-{older}"),"status":status,
                "completedAt":ended,"items":[]}],"nextCursor":format!("older-{older}")}),
            )
        }
        "thread/items/list" if params["turnId"] == "turn-rolled-back" => {
            Err(json!({"code":-32603,"message":"internal error"}))
        }
        "thread/items/list" if params["turnId"] == "turn-no-item-read" => {
            Err(json!({"code":-32601,"message":"unknown method"}))
        }
        "thread/items/list" if params["turnId"] == "turn-0" => {
            if seen.running.load(Ordering::Relaxed) {
                return Some(Err(json!({"code":-32603,"message":"turn is running"})));
            }
            let input = seen.input.lock().unwrap().clone();
            let data: Vec<Value> = input
                .into_iter()
                .map(|client| {
                    json!({"turnId":"turn-0","item":{"type":"userMessage","id":"input",
                    "clientId":client,"content":[]}})
                })
                .collect();
            Ok(json!({"data":data,"nextCursor":null}))
        }
        "thread/items/list"
            if matches!(
                params["turnId"].as_str(),
                Some("turn-wide" | "turn-huge" | "turn-split")
            ) =>
        {
            let turn = params["turnId"].as_str().unwrap();
            let limit = params["limit"].as_u64().unwrap();
            seen.limits.lock().unwrap().push(limit);
            let limit = usize::try_from(limit).unwrap();
            // Each item's size, `None` for the input.
            let sizes = match turn {
                "turn-wide" => vec![Some(40 << 10); 60],
                "turn-huge" => vec![Some(3 << 20), None],
                // `turn-split`
                _ => vec![Some(3 << 20), Some(16), Some(3 << 20)],
            };
            let count = sizes.len();
            // A cursor is the place between items; going backward, the read ends before it.
            let backward = params["sortDirection"] == "desc";
            let at = params["cursor"]
                .as_str()
                .map_or(if backward { count } else { 0 }, |cursor| {
                    cursor.parse().unwrap()
                });
            let (taken, more): (Vec<usize>, _) = if backward {
                let end = at.saturating_sub(limit);
                ((end..at).rev().collect(), (end > 0).then_some(end))
            } else {
                let end = count.min(at + limit);
                ((at..end).collect(), (end < count).then_some(end))
            };
            let input = seen.input.lock().unwrap().clone();
            let data: Vec<Value> = taken
                .into_iter()
                .map(|index| match sizes[index] {
                    Some(size) => json!({"turnId":turn,"item":{"type":"agentMessage",
                        "id":format!("message-{index}"),"text":"x".repeat(size)}}),
                    None => json!({"turnId":turn,"item":{"type":"userMessage",
                        "id":format!("input-{index}"),"clientId":input,"content":[]}}),
                })
                .collect();
            Ok(json!({"data":data,"nextCursor":more.map(|end| end.to_string())}))
        }
        "thread/items/list" if params["turnId"] == "turn-1" => {
            let output = if params.get("deferOutput").is_some() {
                Value::Null
            } else {
                json!("x".repeat(3 << 20))
            };
            Ok(
                json!({"data":[{"turnId":"turn-1","outputDeferred":output.is_null(),
                "item":{"type":"commandExecution","id":"call","command":"make","status":"completed",
                "aggregatedOutput":output}}],"nextCursor":null}),
            )
        }
        "thread/items/list" => Ok(json!({"data":[],"nextCursor":null})),
        "turn/start" => {
            seen.started
                .lock()
                .unwrap()
                .push(params["clientUserMessageId"].clone());
            Ok(json!({"turn":{"id":"turn-next","status":"inProgress","items":[]}}))
        }
        _ => Err(json!({"code":-32601,"message":"unknown method"})),
    })
}

/// Opens a store over `home` with `codex` as its Codex and every other agent absent, and one
/// Codex lead, idle, on one review.
async fn open(home: &std::path::Path, codex: Codex) -> Core {
    let core = Core::open(Options {
        database: AbsolutePath::from_canonical(home.join("reviewq.sqlite3")).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: true,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: crate::AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    let http = Arc::new(HttpClient::new().unwrap());
    let mut agents = absent_agents(&core);
    agents.retain(|agent| agent.descriptor().id != DESCRIPTOR.id);
    agents.push(Arc::new(codex) as Arc<dyn AgentProvider>);
    let trackers = IssueTrackerServices {
        http: http.clone(),
        validation: false,
    };
    let hosting = GitHostingServices {
        http,
        scratch_dir: std::env::temp_dir(),
        validation: false,
        is_key: Arc::new(|_| false),
    };
    let registries = Registries::new(
        AgentRegistry::new(agents).unwrap(),
        GitHostingRegistry::new(&[], &hosting).unwrap(),
        IssueTrackerRegistry::new(&[], &trackers).unwrap(),
    );
    core.install_providers(registries.unwrap()).unwrap();
    let place = home.as_os_str().as_bytes().to_vec();
    core.store()
        .write(move |tx| {
            tx.execute_batch(SEED)?;
            tx.execute(
                "INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
                   delivery,reports_presence,run_activity_holds_messages)
                 VALUES('codex:lead','run','codex',?1,?2,?1,'idle','direct',0,0)",
                rusqlite::params![place, THREAD],
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    core
}

/// One read of `message`, due at once, as the recovery of written messages takes it.
async fn read(core: &Core, message: &DeliveryId) {
    let id = message.to_string();
    let due = core.store().write(move |tx| {
        Ok::<_, Error>(tx.execute("UPDATE outbox SET due_at_ms=0 WHERE delivery_id=?1", [&id])?)
    });
    due.await.unwrap();
    let agent = ProviderId::from_static(DESCRIPTOR.id);
    let sessions = core.sessions();
    let candidates = sessions
        .recoverable_deliveries(&agent, None, 4)
        .await
        .unwrap();
    let candidate = candidates
        .into_iter()
        .find(|candidate| &candidate.cursor.delivery_id == message)
        .unwrap();
    let written = deliver_one(core.clone(), agent, candidate).await;
    assert!(written.unwrap().is_none());
}

/// The delivery ID of the message sent under `submission`.
async fn delivery_of(core: &Core, submission: &'static str) -> DeliveryId {
    let read = core.store().read(move |db| {
        Ok::<_, Error>(db.query_row(
            "SELECT message_id FROM messages WHERE submission_id=?1",
            [submission],
            |row| row.get::<_, String>(0),
        )?)
    });
    read.await.unwrap().parse().unwrap()
}

/// Sends a person's message to the run's lead under `submission`.
async fn send(core: &Core, submission: &str) -> DeliveryId {
    let sessions = core.sessions();
    let sent = sessions.send_to_lead(
        Actor::local_operator(),
        "run".parse().unwrap(),
        None,
        submission.parse().unwrap(),
        MessageBody::new("hello").unwrap(),
        None,
    );
    sent.await.unwrap().value.delivery_id
}

/// Marks `delivery` sent just now into `turn`, an SQL value, with no reply.
async fn sent(core: &Core, delivery: &DeliveryId, turn: &'static str) {
    let id = delivery.to_string();
    let write = core.store().write(move |tx| {
        tx.execute(
            "UPDATE messages SET state='dispatching' WHERE message_id=?1",
            [&id],
        )?;
        tx.execute(
            &format!(
                "UPDATE outbox SET sent_fence=fence, turn_id={turn}, due_at_ms=0,
                   sent_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE delivery_id=?1"
            ),
            [&id],
        )?;
        Ok::<_, Error>(())
    });
    write.await.unwrap();
}

async fn state(core: &Core, delivery: &DeliveryId) -> String {
    let id = delivery.to_string();
    let read = core.store().read(move |db| {
        Ok::<_, Error>(db.query_row(
            "SELECT state FROM messages WHERE message_id=?1",
            [&id],
            |row| row.get(0),
        )?)
    });
    read.await.unwrap()
}
