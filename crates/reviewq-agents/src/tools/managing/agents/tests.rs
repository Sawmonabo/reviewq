//! The managing tools' replies keep their bytes, key order included: five tools called on one
//! review with two runs, and the replies that review does not reach, built from fixed values.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use reviewq_core::actor::Actor;
use reviewq_core::followups::MonitorReceipt;
use reviewq_core::launch::{LaunchReceipt, Unsaved, WaitCause};
use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::{Core, Error, Options};
use reviewq_protocol::api::followups::MonitorState;
use reviewq_protocol::api::launch::LaunchState;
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
        let Value::Object(input) = input else {
            unreachable!()
        };
        let reply = call(services, Actor::agent(), tool, input, until).await;
        let reply = reply.unwrap_or_else(|error| panic!("{case}: {error:?}"));
        replies.insert(case, reply.get().to_owned());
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

/// Opens core with no agent, sends allowed, and one review with two runs.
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
        GitHostingRegistry::new(&[], &hosting).unwrap(),
        IssueTrackerRegistry::new(&[], &trackers).unwrap(),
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
