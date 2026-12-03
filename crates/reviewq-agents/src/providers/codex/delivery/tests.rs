//! A message sent into a turn Codex no longer holds, as after a rollback, ends rejected without
//! proof at its next read, and the session's next message, which waited behind it, is sent. A
//! lost `turn/start` reply reads only the turns since the write. A page too large for the
//! connection is asked again smaller, and a single item too large ends the read of its turn.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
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
use reviewq_core::sessions::{DeliveryState, MessageBody, deliver_one};
use reviewq_core::{Core, Error, Options};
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
/// turns. The newest was cut off by a crash and has no end time. The next ended in 2100, after
/// any write, and its one tool call's output is 3 MiB, past the 2 MiB a reply may carry; each
/// older turn ended at the start of 1970. Codex refuses the turn a rollback removed with an
/// internal error. Two earlier turns hold agent messages: `turn-wide` sixty of 40 KiB, and
/// `turn-huge` one of 3 MiB.
struct Script {
    home: std::path::PathBuf,
    executable: std::path::PathBuf,
    /// The delivery ID of each `turn/start`.
    started: Arc<Mutex<Vec<Value>>>,
    turn_reads: Arc<AtomicUsize>,
    /// The page size of each read of `turn-wide` and `turn-huge`.
    limits: Arc<Mutex<Vec<u64>>>,
    server: tokio::task::JoinHandle<()>,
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
        let (started, turn_reads, limits) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(Mutex::new(Vec::new())),
        );
        let (seen, reads, sizes, server_home) = (
            started.clone(),
            turn_reads.clone(),
            limits.clone(),
            home.clone(),
        );
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (home, seen, reads, sizes) = (
                    server_home.clone(),
                    seen.clone(),
                    reads.clone(),
                    sizes.clone(),
                );
                tokio::spawn(async move {
                    let mut ws = accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(request))) = ws.next().await {
                        let request: Value = serde_json::from_str(&request).unwrap();
                        let Some(reply) = answer(&request, &home, &seen, &reads, &sizes) else {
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
            started,
            turn_reads,
            limits,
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
    let written = deliver_one(core.clone(), agent, candidate).await.unwrap();
    written.unwrap().settle().await.unwrap();
    assert_eq!(*script.started.lock().unwrap(), [json!(second.as_str())]);
    assert_eq!(state(&core, &second).await, "dispatching");
}

/// A `turn/start` whose reply was lost, in a conversation with no end of older turns: the
/// search reads the newest turn, which has no end time, once and goes on; it reads the turn
/// that ended after the write, without its tool's 3 MiB output, and stops at the next, which
/// ended before it. In the first look each read takes one page, so the search goes on from the
/// place kept with the message, as after a restart, and the message ends without proof at the
/// fifth read.
#[tokio::test]
async fn a_lost_start_reply_reads_only_the_turns_since_the_write() {
    let root = tempfile::tempdir().unwrap();
    let script = Script::serve(root.path());
    let core = open(&script.home, script.codex()).await;
    let agent = ProviderId::from_static(DESCRIPTOR.id);
    let message = send(&core, "00000000-0000-4000-8000-0000000000a1").await;
    sent(&core, &message, "NULL").await;
    let sessions = core.sessions();
    let mut reads = 0;
    while state(&core, &message).await == "dispatching" && reads < 8 {
        reads += 1;
        let id = message.to_string();
        let due = core.store().write(move |tx| {
            Ok::<_, Error>(tx.execute("UPDATE outbox SET due_at_ms=0 WHERE delivery_id=?1", [&id])?)
        });
        due.await.unwrap();
        let candidates = sessions.recoverable_deliveries(&agent, None, 4);
        let candidate = candidates.await.unwrap().into_iter().next().unwrap();
        let written = deliver_one(core.clone(), agent.clone(), candidate).await;
        assert!(written.unwrap().is_none());
    }
    assert_eq!(state(&core, &message).await, "rejected");
    assert_eq!((reads, script.turn_reads.load(Ordering::Relaxed)), (5, 3));
}

/// A message in a known turn whose page of items is too large for the connection: each break
/// halves the next page, so `turn-wide` is read in pages of 32 after one break. `turn-huge`'s
/// single item is too large at any size, so after seven breaks, at 64 down to one item, its
/// read stops there and the message ends without proof, its turn never asked again.
#[tokio::test]
async fn a_page_too_large_is_asked_again_smaller_and_a_single_item_ends_its_turn() {
    let root = tempfile::tempdir().unwrap();
    let script = Script::serve(root.path());
    let core = open(&script.home, script.codex()).await;
    let agent = ProviderId::from_static(DESCRIPTOR.id);
    let sessions = core.sessions();
    // The page sizes asked, and the reads: the last of `turn-huge` asks nothing.
    for (submission, turn, pages, read_count) in [
        (
            "00000000-0000-4000-8000-0000000000a1",
            "'turn-wide'",
            vec![64, 32, 32],
            3,
        ),
        (
            "00000000-0000-4000-8000-0000000000a2",
            "'turn-huge'",
            vec![64, 32, 16, 8, 4, 2, 1],
            8,
        ),
    ] {
        script.limits.lock().unwrap().clear();
        let message = send(&core, submission).await;
        sent(&core, &message, turn).await;
        let mut reads = 0;
        while state(&core, &message).await == "dispatching" && reads < 12 {
            reads += 1;
            let id = message.to_string();
            let due = core.store().write(move |tx| {
                Ok::<_, Error>(
                    tx.execute("UPDATE outbox SET due_at_ms=0 WHERE delivery_id=?1", [&id])?,
                )
            });
            due.await.unwrap();
            let candidates = sessions.recoverable_deliveries(&agent, None, 4);
            let candidate = candidates
                .await
                .unwrap()
                .into_iter()
                .find(|candidate| candidate.cursor.delivery_id == message)
                .unwrap();
            let written = deliver_one(core.clone(), agent.clone(), candidate).await;
            assert!(written.unwrap().is_none());
        }
        assert_eq!(state(&core, &message).await, "rejected");
        assert_eq!(*script.limits.lock().unwrap(), pages);
        assert_eq!(reads, read_count);
    }
}

/// Codex's reply to `request`, or `None` for a notification.
fn answer(
    request: &Value,
    home: &std::path::Path,
    started: &Mutex<Vec<Value>>,
    turn_reads: &AtomicUsize,
    limits: &Mutex<Vec<u64>>,
) -> Option<Result<Value, Value>> {
    let params = &request["params"];
    Some(match request["method"].as_str().unwrap() {
        "initialized" => return None,
        "initialize" => Ok(json!({"codexHome":home})),
        "thread/read" => Ok(json!({"thread":{"id":THREAD,"cwd":home,"status":{"type":"idle"}}})),
        "thread/turns/list" => {
            turn_reads.fetch_add(1, Ordering::Relaxed);
            let older = params["cursor"]
                .as_str()
                .and_then(|cursor| cursor.strip_prefix("older-"))
                .map_or(0, |count| count.parse::<u64>().unwrap() + 1);
            let (status, ended) = match older {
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
        "thread/items/list"
            if params["turnId"] == "turn-wide" || params["turnId"] == "turn-huge" =>
        {
            let limit = params["limit"].as_u64().unwrap();
            limits.lock().unwrap().push(limit);
            let (count, size) = if params["turnId"] == "turn-wide" {
                (60, 40 << 10)
            } else {
                (1, 3 << 20)
            };
            let from = params["cursor"]
                .as_str()
                .map_or(0, |cursor| cursor.parse().unwrap());
            let to = count.min(from + limit);
            let data: Vec<Value> = (from..to)
                .map(|at| {
                    json!({"turnId":params["turnId"],"item":{"type":"agentMessage",
                    "id":format!("message-{at}"),"text":"x".repeat(size)}})
                })
                .collect();
            Ok(json!({"data":data,"nextCursor":(to < count).then(|| to.to_string())}))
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
            started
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
