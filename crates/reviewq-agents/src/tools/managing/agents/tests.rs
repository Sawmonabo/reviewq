//! The managing tools' replies keep their bytes, key order included: five tools called on one
//! review with two runs, then a published finding read, searched and a message sent, and the
//! replies that review does not reach, built from fixed values.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use reviewq_core::actor::Actor;
use reviewq_core::followups::MonitorReceipt;
use reviewq_core::launch::{LaunchReceipt, Unsaved, WaitCause};
use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::provider::CallerLookup;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::reports::{save_finding, save_section, set_finding_outcome, submit_review};
use reviewq_core::sessions::run_lead;
use reviewq_core::{Core, Error, Options};
use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
use reviewq_protocol::api::followups::MonitorState;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::IdForm;
use reviewq_protocol::tools::{Tool, ToolNames};
use reviewq_utils::fs::AbsolutePath;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::{Services, alternatives, call, encoded};
use super::{followup_output, launch_output, unsaved_output};
use crate::AGENT_PROVIDERS;

const SUBMISSION: &str = "00000000-0000-4000-8000-000000000001";

#[tokio::test]
async fn each_managing_reply_keeps_its_bytes() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
    let core = open(folder.path().join("reviewq.sqlite3")).await;
    let names = ToolNames {
        git_hosting: "the Git host".to_owned(),
        issue_tracker: "the tracker".to_owned(),
        answers_by_tool: "the agent".to_owned(),
        answers_elsewhere: "the other agent".to_owned(),
        note_id: IdForm {
            pattern: "[0-9]+",
            example: "1",
            hint: "A number.",
            exact: "^[0-9]+$",
            description: "Note IDs.",
        },
        agents: vec!["agent".to_owned()],
    };
    core.install_tool_names(names.clone()).unwrap();
    let services = Services {
        core: &core,
        names: &names,
        browser: "127.0.0.1:8765".parse().unwrap(),
    };
    let until = Instant::now() + Duration::from_secs(30);
    let calls = [
        (
            "search_reviews",
            Tool::SearchReviews,
            json!({"filter": "all"}),
        ),
        (
            "get_findings",
            Tool::GetFindings,
            json!({"target": "review", "sessionKey": "agent:one"}),
        ),
        (
            "answer_agent_question",
            Tool::AnswerAgentQuestion,
            json!({"target": "review", "requestId": "request", "submissionId": SUBMISSION,
                "answers": {}}),
        ),
        (
            "set_thread_followups",
            Tool::SetThreadFollowups,
            json!({"target": "review", "action": "configure", "submissionId": SUBMISSION,
                "threads": []}),
        ),
        (
            "send_agent_message",
            Tool::SendAgentMessage,
            json!({"target": "review", "submissionId": SUBMISSION, "text": "Hello."}),
        ),
    ];
    let mut replies = BTreeMap::new();
    for (case, tool, input) in calls {
        replies.insert(case, reply(services, case, tool, input, until).await);
    }
    // Then one published version whose finding has an outcome, the user's decision and a card,
    // a search that matches that finding, and one message sent to the first run's lead, read
    // again by its submission. What the clock wrote is set, the current version last; its
    // receipt ID is random and its text holds the time it was checked, in a fixed width, so
    // the replies name the ID `RECEIPT` and the text's digest `SHA256`.
    let (receipt, sha256) = publish(&core).await;
    let message = json!({"target": "review", "sessionKey": "agent:one",
        "submissionId": SUBMISSION, "text": "Hello."});
    reply(
        services,
        "send",
        Tool::SendAgentMessage,
        message.clone(),
        until,
    )
    .await;
    let times = format!(
        "UPDATE messages SET created_at_ms=3000, updated_at_ms=3000;
         UPDATE report_versions SET
           published_at_ms=CASE receipt_id WHEN '{receipt}' THEN 4000 ELSE 3000 END,
           checked_at_ms=CASE receipt_id WHEN '{receipt}' THEN 4000 ELSE 3000 END;
         UPDATE notifications SET occurred_at_ms=4000;"
    );
    core.store()
        .write(move |tx| Ok::<_, Error>(tx.execute_batch(&times)?))
        .await
        .unwrap();
    let published = [
        (
            "get_findings_published",
            Tool::GetFindings,
            json!({"target": "review", "sessionKey": "agent:one"}),
        ),
        (
            "search_reviews_matched",
            Tool::SearchReviews,
            json!({"filter": "all", "query": "same invoice twice"}),
        ),
        ("send_agent_message_sent", Tool::SendAgentMessage, message),
    ];
    for (case, tool, input) in published {
        let text = reply(services, case, tool, input, until).await;
        let text = text.replace(&receipt, "RECEIPT").replace(&sha256, "SHA256");
        replies.insert(case, text);
    }
    let review = "review".parse().unwrap();
    let urls = vec!["https://git.example/billing/api/-/merge_requests/7".to_owned()];
    replies.insert(
        "alternatives",
        encoded(&alternatives(urls)).unwrap().get().to_owned(),
    );
    let unsaved = unsaved_output(
        services,
        &review,
        Unsaved::Queued(0, Some(WaitCause::ReviewQ)),
    );
    replies.insert(
        "start_review_unsaved",
        encoded(&unsaved).unwrap().get().to_owned(),
    );
    let launched = launch_output(services, launch()).unwrap();
    replies.insert(
        "start_review_saved",
        encoded(&launched).unwrap().get().to_owned(),
    );
    let followups = followup_output(services, monitor()).unwrap();
    replies.insert(
        "set_thread_followups_saved",
        encoded(&followups).unwrap().get().to_owned(),
    );
    let expected: BTreeMap<&str, String> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/managing-replies.json"
    ))
    .unwrap();
    assert_eq!(
        replies,
        expected,
        "{}",
        serde_json::to_string_pretty(&replies).unwrap()
    );
}

/// Opens core with no agent, the built Git host and issue tracker, sends allowed, and one review
/// with two runs.
async fn open(path: std::path::PathBuf) -> Core {
    let core = Core::open(Options {
        database: AbsolutePath::from_canonical(path).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: true,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    let http = Arc::new(HttpClient::new().unwrap());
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
        AgentRegistry::new(Vec::new()).unwrap(),
        GitHostingRegistry::new(GIT_HOSTING_PROVIDERS, &hosting).unwrap(),
        IssueTrackerRegistry::new(ISSUE_TRACKER_PROVIDERS, &trackers).unwrap(),
    );
    core.install_providers(registries.unwrap()).unwrap();
    let seed = "INSERT INTO settings_projects VALUES('https://git.example',1);
        INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
          VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);
        INSERT INTO runs VALUES('run-one','review','agent:one',1000),('run-two','review','agent:two',2000);
        INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
          delivery,reports_presence,run_activity_holds_messages)
          VALUES('agent:one','run-one','agent',CAST('/home' AS BLOB),'one',CAST('/work' AS BLOB),'idle',
          'polling',1,0),
          ('agent:two','run-two','agent',CAST('/home' AS BLOB),'two',CAST('/work' AS BLOB),'idle',
          'polling',1,0);";
    core.store()
        .write(move |tx| Ok::<_, Error>(tx.execute_batch(seed)?))
        .await
        .unwrap();
    core
}

/// The text of `tool`'s reply to `input`, which must succeed.
async fn reply(
    services: Services<'_>,
    case: &str,
    tool: Tool,
    input: Value,
    until: Instant,
) -> String {
    let Value::Object(input) = input else {
        unreachable!()
    };
    let reply = call(services, Actor::agent(), tool, input, until).await;
    let reply = reply.unwrap_or_else(|error| panic!("{case}: {error:?}"));
    reply.get().to_owned()
}

/// Publishes the first run's report twice through its lead's reviewing calls: the first
/// version files F-01, the second records F-01's outcome. Then the user decides on F-01 in the
/// second. Returns the second version's receipt ID and the SHA-256 of its text.
async fn publish(core: &Core) -> (String, String) {
    let reports = core.reports();
    let agent: ProviderId = "agent".parse().unwrap();
    let lead = |id: &str| CallerLookup {
        call_id: id.to_owned(),
        turn: Some("turn-1".parse().unwrap()),
        find: Arc::new(|db| Ok((run_lead(db, &"agent:one".parse().unwrap())?, None))),
    };
    let finding = json!({"title": "Retry writes the same invoice twice", "severity": "P1",
        "blocking": true, "kind": "functional",
        "locations": [{"path": "src/invoices.rs", "line": 74}],
        "issue": "The retry builds a fresh idempotency key.",
        "consequence": "A lost acknowledgement creates a duplicate invoice.",
        "evidence": {"kind": "observed", "text": "Replaying the request inserted two rows."},
        "proposedComment": "Reuse the stored key."});
    let input = serde_json::from_value(finding).unwrap();
    save_finding(&reports, &agent, lead("file"), input)
        .await
        .unwrap();
    for section in ["summary", "rationale", "flow", "changes", "verification"] {
        let body = match section {
            "flow" => "```mermaid\nflowchart LR\n  Retry --> Store\n```\n\nA retry reads the key.",
            "changes" => {
                "| Before | After |\n| --- | --- |\n| A new key | The first key |\n\n\
                 | Affected operation | What changes | Source |\n| --- | --- | --- |\n\
                 | Retry | Reuses the key | src/invoices.rs |"
            }
            _ => "Retries reuse the first key.",
        };
        let input = serde_json::from_value(json!({"section": section, "body": body})).unwrap();
        save_section(&reports, &agent, lead(section), input)
            .await
            .unwrap();
    }
    let close = json!({"verdict": "request_changes", "revision": {"sha": format!("{:040}", 0)},
        "fullReview": true});
    let input = serde_json::from_value(close.clone()).unwrap();
    submit_review(&reports, &agent, lead("first"), input)
        .await
        .unwrap();
    let outcome = json!({"id": "F-01", "expectedRevision": 1, "outcome": "still_present",
        "reason": "The retry still builds a fresh key.", "checkedSha": format!("{:040}", 1)});
    let input = serde_json::from_value(outcome).unwrap();
    set_finding_outcome(&reports, &agent, lead("assess"), input)
        .await
        .unwrap();
    let input = serde_json::from_value(close).unwrap();
    submit_review(&reports, &agent, lead("second"), input)
        .await
        .unwrap();
    let (receipt, sha256) = core
        .store()
        .read(|db| {
            let sql = "SELECT h.receipt_id, a.sha256 FROM report_heads h
                JOIN report_versions v USING(run_id, receipt_id) JOIN artifacts a USING(artifact_id)
                WHERE h.run_id='run-one'";
            let row = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
            Ok::<_, Error>(db.query_row(sql, [], row)?)
        })
        .await
        .unwrap();
    let decision = json!({"submissionId": "00000000-0000-4000-8000-000000000003",
        "expectedVersion": "0", "receiptId": &receipt, "findingId": "F-01",
        "disposition": {"blocking": false, "publication": "withheld",
            "reason": "Accepted risk for this release."}});
    let request = serde_json::from_value(decision).unwrap();
    reports
        .set_disposition(Actor::local_operator(), "run-one".parse().unwrap(), request)
        .await
        .unwrap();
    (receipt, sha256)
}

/// A confirmed launch of the first run.
fn launch() -> LaunchReceipt {
    LaunchReceipt {
        id: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
        review: "review".parse().unwrap(),
        submission: SUBMISSION.parse().unwrap(),
        state: LaunchState::Confirmed,
        run: Some("run-one".parse().unwrap()),
        session: Some("agent:one".parse().unwrap()),
        agent_session_id: Some("one".parse().unwrap()),
        job: Some("job".to_owned()),
        locator: None,
        agent_home: None,
        checkout: None,
        observed_input: None,
        provider: "agent".parse().unwrap(),
        created_at_ms: 1000,
        updated_at_ms: 2000,
    }
}

/// A saved follow-up command on the review.
fn monitor() -> MonitorReceipt {
    MonitorReceipt {
        review: "review".parse().unwrap(),
        submission: SUBMISSION.parse().unwrap(),
        generation: Revision::try_from(3_u64).unwrap(),
        state: MonitorState::Enabled,
        batch_id: None,
    }
}
