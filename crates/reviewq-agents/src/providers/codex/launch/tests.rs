use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures_util::{SinkExt, StreamExt};
use reviewq_core::launch::{LaunchAsk, LaunchCheck, LaunchHandOver, LaunchOutcome, LaunchRead};
use reviewq_core::providers::agents::identity::{
    AgentBinding, AgentIdentity, LeadTarget, SessionTarget,
};
use reviewq_core::providers::agents::provider::AgentLauncher;
use reviewq_core::sessions::{AgentReply, Arrival, NextRead, SettleRead};
use reviewq_protocol::ids::DeliveryId;
use reviewq_utils::fs::AbsolutePath;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use super::Codex;
use crate::providers::codex::descriptor::DESCRIPTOR;

/// Codex accepted the review's first turn, and its record, read at once, did not show the turn
/// yet. The launch does not end there: it reads **Starting** while the settling task holds it,
/// and the settling task's next read, once Codex's record shows the turn with the launch's
/// input, finds it arrived, which records it **Running**. The synthetic daemon lives in a private
/// folder; no Codex runs.
#[tokio::test]
async fn a_first_turn_codex_shows_after_its_reply_arrives_on_a_later_read() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = home.join("control.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let executable = home.join("discover-codex");
    let discovery = json!({"status":"running","socketPath":socket,"appServerVersion":"synthetic"});
    fs::write(
        &executable,
        format!("#!/bin/sh\nprintf '%s\\n' '{discovery}'\n"),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let (thread, turn, delivery) = (
        "00000000-0000-4000-8000-000000000003",
        "turn-1",
        "00000000-0000-4000-8000-000000000004",
    );

    let shown = Arc::new(AtomicBool::new(false));
    let shows = shown.clone();
    let server_home = home.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(request))) = ws.next().await {
            let request: Value = serde_json::from_str(&request).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({"codexHome":server_home}),
                "initialized" => continue,
                "thread/read" => json!({"thread":{"id":thread,"cwd":server_home,
                    "status":{"type":"active","activeFlags":[]}}}),
                // Codex's record holds the turn only after the first read.
                "thread/turns/list" if shows.load(Ordering::Relaxed) => {
                    json!({"data":[{"id":turn,"status":"inProgress","items":[
                        {"type":"userMessage","id":"input-1","clientId":delivery,"content":[]}
                    ]}]})
                }
                "thread/turns/list" => json!({"data":[]}),
                "thread/items/list" if shows.load(Ordering::Relaxed) => {
                    json!({"data":[{"turnId":turn,"item":
                        {"type":"userMessage","id":"input-1","clientId":delivery,"content":[]}
                    }]})
                }
                "thread/items/list" => json!({"data":[]}),
                other => panic!("the launch's reads requested unexpected method {other}"),
            };
            let reply = json!({"id":request["id"],"result":result});
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
    });

    let codex = Codex::new(executable, home.clone(), None).unwrap();
    let home = AbsolutePath::from_canonical(home).unwrap();
    let lead = LeadTarget::new(
        SessionTarget::new(
            "review".parse().unwrap(),
            "run".parse().unwrap(),
            "session".parse().unwrap(),
        ),
        AgentBinding::new(
            AgentIdentity::new(
                DESCRIPTOR.provider_id().unwrap(),
                home.clone(),
                thread.parse().unwrap(),
            ),
            home,
        ),
    );
    let delivery: DeliveryId = delivery.parse().unwrap();
    // `turn/start`'s success reply, from a Codex that records the delivery ID with the input.
    let replied = AgentReply::Accepted {
        turn: Some(turn.parse().unwrap()),
        proves_arrival: false,
    };
    let read = SettleRead {
        turn: None,
        server: None,
        watching: false,
        latest_only: true,
        written_at_ms: None,
        next: NextRead::default(),
    };
    let LaunchOutcome::Handed(over) = codex.first_look(&lead, &delivery, read, replied).await
    else {
        panic!("a first turn Codex does not show yet was not handed to the settling task");
    };
    let LaunchHandOver::Written { reply: None, read } = *over else {
        panic!("the hand-over did not carry the first turn's read");
    };
    assert_eq!(read.turn.as_ref().map(|turn| turn.as_str()), Some(turn));

    shown.store(true, Ordering::Relaxed);
    let check = LaunchCheck {
        delivery,
        created_at_ms: 0,
        target: Some(lead),
        locator: None,
        checkout: None,
        agent_id: None,
        agent_job_id: None,
        agent_home: None,
        ask: LaunchAsk::Rule(read),
    };
    let LaunchRead::Arrival(Arrival::Arrived { input, .. }, _) = codex.settle_launch(check).await
    else {
        panic!("the settling task's read did not find the first turn Codex shows");
    };
    assert_eq!(input.turn_id.as_str(), turn);
    assert_eq!(
        input.entry_id.as_ref().map(|entry| entry.as_str()),
        Some("input-1")
    );
}

/// A launch whose first turn's reply was lost is found in Codex's record however far back the
/// turn is: each read of the settling task takes a bounded piece of the record and hands its
/// place to the next one, which goes on from there. The first turn is 1, 17 and 10,000 turns
/// back, a page each, with no end of turns before it that ended before the write. Each turn
/// costs two requests, its header and a page of its items, so a read of sixteen requests covers
/// eight turns. The walk reads only the turns since the write: when the first turn does not
/// hold the launch's input, it stops at the next header, which ended before the write, and
/// reads no item of it. The synthetic daemon lives in a private folder; no Codex runs.
#[tokio::test]
async fn a_first_turn_whose_reply_was_lost_is_found_at_any_distance() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = home.join("control.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let executable = home.join("discover-codex");
    let discovery = json!({"status":"running","socketPath":socket,"appServerVersion":"synthetic"});
    fs::write(
        &executable,
        format!("#!/bin/sh\nprintf '%s\\n' '{discovery}'\n"),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let (thread, delivery) = (
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
    );

    // The turns since the write, whether the first holds the launch's input, and the headers
    // and item pages read.
    let (turns, holds, headers, pages) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let (count, input, listed, read) =
        (turns.clone(), holds.clone(), headers.clone(), pages.clone());
    let server_home = home.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(request))) = ws.next().await {
            let request: Value = serde_json::from_str(&request).unwrap();
            let params = &request["params"];
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({"codexHome":server_home}),
                "initialized" => continue,
                "thread/read" => json!({"thread":{"id":thread,"cwd":server_home,
                    "status":{"type":"idle"}}}),
                // Newest first, one turn a page, without items: the turns since the write
                // ended in 2100, the oldest of them is the launch's, and each turn before it
                // ended at the start of 1970.
                "thread/turns/list" => {
                    listed.fetch_add(1, Ordering::Relaxed);
                    let since = count.load(Ordering::Relaxed);
                    let at: usize = params["cursor"]
                        .as_str()
                        .map_or(0, |cursor| cursor.parse().unwrap());
                    let (id, ended) = match since.checked_sub(at + 1) {
                        Some(index) => (format!("turn-{index}"), 4_102_444_800_u64),
                        None => (format!("before-{}", at - since), 1),
                    };
                    json!({"data":[{"id":id,"status":"completed","completedAt":ended,
                        "items":[]}],"nextCursor":(at + 1).to_string()})
                }
                "thread/items/list" => {
                    read.fetch_add(1, Ordering::Relaxed);
                    let turn = params["turnId"].as_str().unwrap();
                    assert!(
                        turn.starts_with("turn-"),
                        "a turn before the write was read"
                    );
                    let data = if turn == "turn-0" && input.load(Ordering::Relaxed) {
                        json!([{"turnId":turn,"item":{"type":"userMessage","id":"input-0",
                            "clientId":delivery,"content":[]}}])
                    } else {
                        json!([])
                    };
                    json!({"data":data,"nextCursor":null})
                }
                other => panic!("the launch's reads requested unexpected method {other}"),
            };
            let reply = json!({"id":request["id"],"result":result});
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
    });

    let codex = Codex::new(executable, home.clone(), None).unwrap();
    let home = AbsolutePath::from_canonical(home).unwrap();
    let lead = LeadTarget::new(
        SessionTarget::new(
            "review".parse().unwrap(),
            "run".parse().unwrap(),
            "session".parse().unwrap(),
        ),
        AgentBinding::new(
            AgentIdentity::new(
                DESCRIPTOR.provider_id().unwrap(),
                home.clone(),
                thread.parse().unwrap(),
            ),
            home,
        ),
    );
    let delivery: DeliveryId = delivery.parse().unwrap();
    for (distance, found) in [1, 17, 10_000]
        .into_iter()
        .flat_map(|at| [(at, false), (at, true)])
    {
        turns.store(distance, Ordering::Relaxed);
        holds.store(found, Ordering::Relaxed);
        headers.store(0, Ordering::Relaxed);
        pages.store(0, Ordering::Relaxed);
        let mut next = NextRead::default();
        let mut reads = 0;
        let input = loop {
            reads += 1;
            assert!(
                reads <= distance / 8 + 2,
                "the reads did not go on from their place at {distance} turns back"
            );
            let check = LaunchCheck {
                delivery: delivery.clone(),
                created_at_ms: 0,
                target: Some(lead.clone()),
                locator: None,
                checkout: None,
                agent_id: None,
                agent_job_id: None,
                agent_home: None,
                ask: LaunchAsk::Rule(Box::new(SettleRead {
                    turn: None,
                    server: None,
                    watching: false,
                    latest_only: false,
                    written_at_ms: Some(1_700_000_000_000),
                    next: next.clone(),
                })),
            };
            match codex.settle_launch(check).await {
                LaunchRead::Arrival(Arrival::Arrived { input, .. }, _) => break Some(input),
                LaunchRead::Arrival(Arrival::NoProof { .. }, _) if !found => break None,
                LaunchRead::Arrival(Arrival::Pending { turn: None }, kept) => next = *kept,
                _ => panic!("a read at {distance} turns back did not go on"),
            }
        };
        let read = (
            headers.load(Ordering::Relaxed),
            pages.load(Ordering::Relaxed),
        );
        assert_eq!(read, (distance + usize::from(!found), distance));
        let Some(input) = input else { continue };
        assert_eq!(input.turn_id.as_str(), "turn-0");
        assert_eq!(
            input.entry_id.as_ref().map(|entry| entry.as_str()),
            Some("input-0")
        );
    }
}
