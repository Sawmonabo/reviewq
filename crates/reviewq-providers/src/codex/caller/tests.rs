use std::os::unix::fs::PermissionsExt;

use reviewq_core::hosts::identity::HostProvider;
use reviewq_core::providers::agents::provider::{AgentSessions, CallerClaim};
use reviewq_core::reports::{
    FindingBasis, FindingDetails, FindingFields, FindingInput, FindingLocation, save_finding,
};
use reviewq_core::{Core, Error, Options};
use reviewq_protocol::api::reports::{FindingBasisKind, FindingKind, Severity};
use reviewq_utils::fs::AbsolutePath;
use serde_json::json;

use super::CodexSessions;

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
    })
    .await
    .unwrap();
    let lead = |run: &str, profile: &str| {
        format!(
            "INSERT INTO runs VALUES('{run}','review','codex:{run}',0);
             INSERT INTO sessions(session_key,run_id,provider,profile,native_id,cwd,host_activity)
               VALUES('codex:{run}','{run}','codex',CAST('{profile}' AS BLOB),'thread',CAST('/work' AS BLOB),'idle');"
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
        async move {
            save_finding(
                &reports,
                HostProvider::Codex,
                caller,
                FindingInput::New(fields()),
            )
            .await
        }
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
    assert_eq!(filed.run, "codex-run".parse().unwrap());
    register(lead("other-run", "/other-codex")).await.unwrap();
    assert!(matches!(
        file("codex-again").await,
        Err(Error::InvalidFields(_))
    ));
    core.close().await.unwrap();
}

fn fields() -> FindingFields {
    FindingFields {
        title: "Retry writes the same invoice twice".into(),
        severity: Severity::P1,
        blocking: true,
        kind: FindingKind::Functional,
        category: None,
        body: FindingDetails {
            locations: vec![FindingLocation {
                path: "src/invoices.rs".into(),
                line: Some(74),
            }],
            issue: "The retry builds a fresh idempotency key after the first insert commits."
                .into(),
            consequence: "A lost acknowledgement creates a duplicate invoice.".into(),
            evidence: FindingBasis {
                kind: FindingBasisKind::Observed,
                text: "Replaying the request after a dropped reply inserted two rows.".into(),
            },
            proposed_comment: None,
            reply_to_note: None,
            details: None,
        },
    }
}
