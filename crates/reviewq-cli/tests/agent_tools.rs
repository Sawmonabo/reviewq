//! The agent tools' two doors on a running validation service: `/mcp` admits the agent key
//! the service created and no other, and the agent's bridge's management call reaches a
//! handler from a session that links no review.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use reviewq_agents::AGENT_PROVIDERS;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

const REVIEWQ: &str = env!("CARGO_BIN_EXE_reviewq");

/// Starts `reviewq serve` on a private runtime in `root` and returns it with its dashboard
/// address once it is operational.
async fn serve(root: &Path) -> (Child, String) {
    let web = root.join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "<!doctype html>").unwrap();
    let mut service = Command::new(REVIEWQ)
        .args(["serve", "--validation", "--port", "0", "--runtime-root"])
        .arg(root.join("data"))
        .arg("--web")
        .arg(&web)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(service.stdout.take().unwrap()).lines();
    let address = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(address) = line.strip_prefix("ReviewQ http://") {
                return address.trim_end_matches('/').to_owned();
            }
        }
        panic!("the service stopped before it was operational");
    })
    .await
    .expect("the service starts");
    (service, address)
}

/// The hidden command an agent's plugin runs for its management calls: the one whose
/// argument takes `manage`.
fn bridge_command() -> &'static str {
    AGENT_PROVIDERS
        .iter()
        .flat_map(|agent| agent.hidden_commands)
        .find(|command| {
            command
                .args
                .iter()
                .any(|arg| arg.choices.contains(&"manage"))
        })
        .expect("an agent declares a bridge that takes manage calls")
        .name
}

/// Runs `reviewq --data-dir <data_dir> internal <arguments>` with `input` on stdin and returns
/// whether it succeeded and what it printed.
async fn internal(data_dir: &Path, arguments: &[&str], input: &[u8]) -> (bool, Vec<u8>) {
    let mut helper = Command::new(REVIEWQ)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("internal")
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = helper.stdin.take().unwrap();
    stdin.write_all(input).await.unwrap();
    drop(stdin);
    let output = helper.wait_with_output().await.unwrap();
    (output.status.success(), output.stdout)
}

#[tokio::test]
async fn the_agent_tools_answer_on_both_doors() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let data_dir = root.join("data");
    let (mut service, address) = serve(&root).await;

    // The header helper prints only the key the service created; it is never printed here.
    let (printed, headers) = internal(&data_dir, &["mcp-headers"], b"").await;
    assert!(printed, "mcp-headers succeeds");
    let headers: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&headers).unwrap();
    let bearer = headers["Authorization"].as_str().unwrap().to_owned();
    assert!(headers.len() == 1 && bearer.starts_with("Bearer ") && bearer.len() == 50);
    let mode = std::fs::metadata(data_dir.join("agent-key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let initialize = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "agent-tools-test", "version": "1"},
        },
    });
    let port = address.rsplit_once(':').unwrap().1;
    let initialize_with = |bearer: String| {
        client
            .post(format!("http://localhost:{port}/mcp"))
            .header("authorization", bearer)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(initialize.to_string())
            .send()
    };
    let admitted = initialize_with(bearer).await.unwrap().status();
    let other = format!("Bearer {}", "A".repeat(43));
    let refused = initialize_with(other).await.unwrap().status();
    assert!(
        admitted.is_success(),
        "the agent key is admitted: {admitted}"
    );
    assert_eq!(refused, reqwest::StatusCode::UNAUTHORIZED);

    // An agent session that links no review, and carries no companion proof, still searches.
    let session = "0e7b1c58-8f3e-4c55-9a51-3f6c2f0b6a11";
    let call = br#"{"tool":"search_reviews","callId":"toolu_01","input":{"filter":"all"}}"#;
    let (answered, reply) = internal(&data_dir, &[bridge_command(), "manage", session], call).await;
    assert!(answered, "the bridge answers");
    let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["data"]["total"], 0, "{reply}");

    service.kill().await.unwrap();
}
