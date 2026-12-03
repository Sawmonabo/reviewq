use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::provider::{AgentSessions, CallerClaim};
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::reports::save_finding;
use reviewq_core::{Core, Error, Options};
use reviewq_protocol::tools::reviewing::SaveFinding;
use reviewq_utils::fs::AbsolutePath;
use serde_json::json;

use super::CodexSessions;
use crate::providers::codex;
use crate::providers::codex::descriptor::DESCRIPTOR;

/// A Codex call is bound by its thread alone, with no credential of its own: the thread that
/// leads a run of a configured project files in that run. A thread two profiles registered
/// cannot be told apart, so its call is refused.
#[tokio::test]
async fn a_codex_call_binds_by_its_thread() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let database = AbsolutePath::from_canonical(temp.path().join("reports.sqlite3")).unwrap();
    let core = Core::open(Options {
        database,
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: crate::AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    // The refusal is worded from the calling agent's registered descriptor.
    let http = Arc::new(HttpClient::new().unwrap());
    let hosting = GitHostingServices {
        http: http.clone(),
        scratch_dir: temp.path().to_owned(),
        validation: false,
        is_key: Arc::new(|_| false),
    };
    let trackers = IssueTrackerServices {
        http,
        validation: false,
    };
    let registries = Registries::new(
        AgentRegistry::new(vec![Arc::new(codex::provider::ABSENT)]).unwrap(),
        GitHostingRegistry::new(&[], &hosting).unwrap(),
        IssueTrackerRegistry::new(&[], &trackers).unwrap(),
    );
    core.install_providers(registries.unwrap()).unwrap();
    let lead = |run: &str, profile: &str| {
        format!(
            "INSERT INTO runs VALUES('{run}','review','codex:{run}',0);
             INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
               delivery,reports_presence,run_activity_holds_messages)
               VALUES('codex:{run}','{run}','codex',CAST('{profile}' AS BLOB),'thread',CAST('/work' AS BLOB),'idle',
               'direct',0,1);"
        )
    };
    let register = |sql: String| {
        core.store().write(move |tx| {
            tx.execute_batch(&sql)?;
            Ok::<_, Error>(())
        })
    };
    let file = |id: &'static str| {
        let meta = json!({"threadId": "thread", "callId": id, "x-codex-turn-metadata": {"turn_id": "turn-1"}});
        let Some(meta) = meta.as_object().cloned() else {
            panic!("the metadata is an object");
        };
        let caller = CodexSessions.read_caller(CallerClaim::Mcp(meta)).unwrap();
        let reports = core.reports();
        async move { save_finding(&reports, &DESCRIPTOR.provider_id()?, caller, finding()).await }
    };
    register(
        "INSERT INTO settings_projects VALUES('https://git.example',1);
         INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
           VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);"
            .to_owned(),
    )
    .await
    .unwrap();
    register(lead("codex-run", "/codex")).await.unwrap();
    let filed = file("codex-file").await.unwrap();
    assert_eq!(filed.id.to_string(), "F-01");
    let run: String = core
        .store()
        .read(|db| {
            let sql = "SELECT run_id FROM report_tool_calls WHERE call_id='codex-file'";
            Ok::<_, Error>(db.query_row(sql, [], |row| row.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(run, "codex-run");
    register(lead("other-run", "/other-codex")).await.unwrap();
    let Err(Error::InvalidFields(refusal)) = file("codex-again").await else {
        panic!("a thread two profiles registered is refused")
    };
    assert!(
        refusal[0]
            .message
            .starts_with("ReviewQ cannot tie this conversation to a review")
    );
    core.close().await.unwrap();
}

fn finding() -> SaveFinding {
    let input = json!({
        "title": "Retry writes the same invoice twice",
        "severity": "P1",
        "blocking": true,
        "kind": "functional",
        "locations": [{"path": "src/invoices.rs", "line": 74}],
        "issue": "The retry builds a fresh idempotency key after the first insert commits.",
        "consequence": "A lost acknowledgement creates a duplicate invoice.",
        "evidence": {"kind": "observed", "text": "Replaying the request after a dropped reply inserted two rows."},
    });
    serde_json::from_value(input).unwrap()
}
