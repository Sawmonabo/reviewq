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
        latest_only: false,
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

/// A launch whose first turn's reply was lost is decided by one read of Codex's record however
/// long the conversation grew: its input can only be in the first turn, so the read asks for
/// the oldest turn's header and one page of its first items, and nothing else. The
/// conversation holds 1 and then 500 turns, with the launch's input in its first turn or not.
/// The synthetic daemon lives in a private folder; no Codex runs.
#[tokio::test]
async fn a_first_turn_whose_reply_was_lost_is_found_in_one_read_at_any_length() {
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

    // The conversation's turns, whether the first holds the launch's input, and the headers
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
                // Only the oldest turn's header is asked for, from the start.
                "thread/turns/list" => {
                    listed.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(
                        params["sortDirection"], "asc",
                        "the turns were read newest first"
                    );
                    assert!(
                        params["cursor"].is_null(),
                        "a read went past the first turn"
                    );
                    let more = (count.load(Ordering::Relaxed) > 1).then_some("1");
                    json!({"data":[{"id":"turn-0","status":"completed","items":[]}],
                        "nextCursor":more})
                }
                "thread/items/list" => {
                    read.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(params["turnId"], "turn-0", "a later turn was read");
                    let data = if input.load(Ordering::Relaxed) {
                        json!([{"turnId":"turn-0","item":{"type":"userMessage","id":"input-0",
                            "clientId":delivery,"content":[]}}])
                    } else {
                        json!([])
                    };
                    json!({"data":data,"nextCursor":"more"})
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
    for (length, found) in [1, 500]
        .into_iter()
        .flat_map(|length| [(length, false), (length, true)])
    {
        turns.store(length, Ordering::Relaxed);
        holds.store(found, Ordering::Relaxed);
        headers.store(0, Ordering::Relaxed);
        pages.store(0, Ordering::Relaxed);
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
                written_at_ms: None,
                next: NextRead::default(),
            })),
        };
        match (codex.settle_launch(check).await, found) {
            (LaunchRead::Arrival(Arrival::Arrived { input, .. }, _), true) => {
                assert_eq!(input.turn_id.as_str(), "turn-0");
                assert_eq!(
                    input.entry_id.as_ref().map(|entry| entry.as_str()),
                    Some("input-0")
                );
            }
            (LaunchRead::Arrival(Arrival::NoProof { .. }, _), false) => {}
            _ => panic!("one read of a conversation of {length} turns did not decide the launch"),
        }
        let read = (
            headers.load(Ordering::Relaxed),
            pages.load(Ordering::Relaxed),
        );
        assert_eq!(
            read,
            (1, 1),
            "a conversation of {length} turns took more than one read"
        );
    }
}
