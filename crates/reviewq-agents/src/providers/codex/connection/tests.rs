use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_tungstenite::{accept_async, tungstenite::Message};

use super::{Connection, DEADLINE, Effect, Tools, home_owner};

/// A guard whose check is slow, as a store read waiting its turn is, no longer stops the
/// loop: calls queued after it are written and answered meanwhile, and it is written once
/// its check passes, even after longer than a reply may take. The synthetic daemon lives in a
/// private folder; no Codex runs.
#[tokio::test]
async fn a_slow_guard_check_leaves_the_session_serving_other_calls() {
    let root = tempfile::tempdir().unwrap();
    let (codex_home, listener, executable) = synthetic_daemon(root.path());
    let written = Arc::new(Mutex::new(Vec::new()));
    let seen = written.clone();
    let home = codex_home.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(request))) = ws.next().await {
            let request: Value = serde_json::from_str(&request).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({"codexHome":home}),
                "initialized" => continue,
                method => {
                    seen.lock().unwrap().push(method.to_owned());
                    json!({})
                }
            };
            let reply = json!({"id":request["id"],"result":result});
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
    });

    let connection = Connection::new(
        executable,
        codex_home.clone(),
        home_owner(&codex_home).unwrap(),
    );
    let (release, held) = oneshot::channel();
    let guarded = connection.round_trip("guarded", json!({}), Some(Effect::Wait(held)), None);
    let others = async {
        for _ in 0..3 {
            assert!(
                connection
                    .round_trip("plain", json!({}), None, None)
                    .await
                    .is_ok()
            );
        }
        // A check may outlast a written request's own wait for its reply. The clock is
        // moved, not waited on, and only once the session is open, so its socket and the
        // discovery child run in real time.
        tokio::time::pause();
        tokio::time::advance(DEADLINE + Duration::from_secs(1)).await;
        release.send(()).unwrap();
        tokio::time::resume();
    };
    let (guarded, ()) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(guarded, others)
    })
    .await
    .expect("calls behind a slow guard check were answered");
    assert!(guarded.is_ok());
    assert_eq!(
        *written.lock().unwrap(),
        ["plain", "plain", "plain", "guarded"]
    );
}

/// Codex reports whether ReviewQ's tools started in a new conversation in a notification that
/// can come before the `thread/start` reply naming the conversation, or after it. Either way
/// the launch reads it from the session that answered: a failed start sent before the reply,
/// with Codex's reason, and a ready one sent while the launch already waits. A conversation
/// Codex reports nothing of is not counted as failed once the quiet wait passes.
#[tokio::test]
async fn a_tool_startup_report_reaches_the_launch_before_or_after_the_reply() {
    let root = tempfile::tempdir().unwrap();
    let (codex_home, listener, executable) = synthetic_daemon(root.path());
    let (send_ready, ready) = oneshot::channel::<()>();
    let home = codex_home.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let mut ready = Some(ready);
        let status = |thread: &str, status: &str| {
            let error = "handshaking with MCP server failed";
            json!({"method":"mcpServer/startupStatus/updated",
                "params":{"threadId":thread,"name":"reviewq","status":status,"error":error}})
        };
        while let Some(Ok(Message::Text(request))) = ws.next().await {
            let request: Value = serde_json::from_str(&request).unwrap();
            let method = request["method"].as_str().unwrap().to_owned();
            if method == "initialized" {
                continue;
            }
            let mut send = async |frame: Value| {
                ws.send(Message::Text(frame.to_string().into()))
                    .await
                    .unwrap();
            };
            let reply = |result: Value| json!({"id":request["id"],"result":result});
            match method.as_str() {
                "initialize" => send(reply(json!({"codexHome":home}))).await,
                "first" => {
                    send(status("one", "failed")).await;
                    send(reply(json!({}))).await;
                }
                _ => {
                    send(reply(json!({}))).await;
                    ready.take().unwrap().await.unwrap();
                    send(status("two", "ready")).await;
                }
            }
        }
    });

    let connection = Connection::new(
        executable,
        codex_home.clone(),
        home_owner(&codex_home).unwrap(),
    );
    let by = || Instant::now() + Duration::from_secs(10);
    let (_, session) = connection.request("first", json!({})).await.unwrap();
    let failed = session.tools.connected("one", by(), by()).await;
    assert!(
        matches!(failed, Tools::Failed(reason) if reason.contains("handshaking with MCP server failed"))
    );
    let (_, session) = connection.request("second", json!({})).await.unwrap();
    let (connected, ()) = tokio::join!(session.tools.connected("two", by(), by()), async {
        send_ready.send(()).unwrap();
    });
    assert!(matches!(connected, Tools::Ready));
    let quiet_by = Instant::now() + Duration::from_millis(200);
    let silent = session.tools.connected("three", quiet_by, by()).await;
    assert!(matches!(silent, Tools::Unreported(_)));
}

/// A private Codex home holding a daemon socket to accept and a discovery program that
/// names it, as `codex app-server daemon version` does. No Codex runs.
fn synthetic_daemon(root: &Path) -> (PathBuf, UnixListener, PathBuf) {
    let home = root.canonicalize().unwrap();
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
    (home, listener, executable)
}
