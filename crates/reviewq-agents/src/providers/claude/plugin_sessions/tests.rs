//! A restarted Claude plugin session: unknown after a restart, a permission prompt stored
//! unbound and when a report binds it, a pressed turn's stop when the turn ends abnormally, a
//! delivery authorized under its offer's fence, when the process hosting the session is proven
//! dead, and when a link needs the session's proof. A hand-over its plugin did not report, past
//! its claim time: the next offer reads the transcript, and once the process is gone the pass
//! over such leases ends it, whether or not the transcript can be read.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use reviewq_core::actor::Actor;
use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::TranscriptAnchor;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::agents::services::{AgentStore, Polling, Presence};
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::sessions::{
    LeaseOffer, MessageBody, SessionActivity, SessionState, TurnResult, lead_for_run,
    settle_unattended,
};
use reviewq_core::transcripts::{FilePosition, TranscriptSession};
use reviewq_core::{Core, Error, Options};
use reviewq_utils::fs::AbsolutePath;

use super::{ClaudeHost, ClaudeReport, permission, prove, turn_ended, workflow_context};
use crate::providers::absent_agents;

#[tokio::test]
async fn a_restarted_plugin_session_is_unknown_until_its_host_is_proven_dead() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
    let store = open(folder.path().join("reviewq.sqlite3")).await;
    // After a restart a session that has not reported yet is unknown: neither idle for
    // dispatch nor ended, whatever it last reported, until the watch lets it be gone.
    let presence = "INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,
        turn_id) VALUES('claude:lead',printf('%032d',0),1,1000,'turn-1')";
    sql(&store, presence).await;
    let plugin = "INSERT INTO claude_plugin_sessions(session_key,latest_prompt_manual,proof_sha256)
        VALUES('claude:lead',0,zeroblob(32))";
    sql(&store, plugin).await;
    let lead = store
        .store()
        .read(|db| Ok::<_, Error>(lead_for_run(db, &"run".parse().unwrap())?.unwrap()));
    let lead = lead.await.unwrap();
    let agent = AgentStore::new(&store);
    let live = async || {
        let lead = lead.clone();
        let context = agent.read(move |db| workflow_context(db, lead, None));
        let context = context.await.unwrap();
        (context.active_turn.is_some(), context.idle)
    };
    sql(&store, "UPDATE sessions SET state='working'").await;
    assert_eq!(live().await, (false, false));
    // A permission prompt from Claude's own hook shows the session present, and is kept, and
    // the stop gate's neutral copy of it holds with it.
    prompt(&store, &lead).await;
    assert!(permission_pending(&store).await);
    sql(&store, "UPDATE sessions SET state='idle'").await;
    assert_eq!(live().await, (false, false));
    // It ends with its turn, so the next report of a new turn raises no alert.
    finish(&store, &lead, "turn-1", true).await;
    assert!(!permission_pending(&store).await);
    let (zero, one) = ("0".repeat(32), "1".repeat(32));
    let working = report(&zero, 2, SessionState::Working, "turn-2");
    heartbeat(&store, &lead, working).await.unwrap();
    assert_eq!(shown(&store).await, ("working".into(), None));
    // A pressed turn that ends in another way, as on Esc, marks its stop over for one read of
    // the job list, while the presence still names that turn.
    let pressed = "INSERT INTO interrupts(run_id,lead_session_key,agent_turn_id,agent_job_id,state,
        presence_generation) VALUES('run','claude:lead','turn-2','job2','reserved',printf('%032d',0))";
    sql(&store, pressed).await;
    // One that lands after its turn ended is dropped by a report naming that ended turn.
    finish(&store, &lead, "turn-2", false).await;
    let marked = store.store().read(|db| {
        let sql = "SELECT check_at_ms IS NOT NULL FROM interrupts WHERE agent_turn_id='turn-2'";
        Ok::<_, Error>(db.query_row(sql, [], |row| row.get::<_, bool>(0))?)
    });
    assert!(marked.await.unwrap());
    sql(&store, "UPDATE session_presence SET seen_at_ms=1000").await;
    prompt(&store, &lead).await;
    let idle = report(&zero, 3, SessionState::Idle, "turn-2");
    heartbeat(&store, &lead, idle).await.unwrap();
    assert_eq!(shown(&store).await, ("idle".into(), None));
    // A message sent to the idle lead is offered to its session and authorized at the end of
    // the conversation, under the offer's fence.
    let sessions = store.sessions();
    let sent = sessions.send_to_lead(
        Actor::local_operator(),
        "run".parse().unwrap(),
        None,
        "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        MessageBody::new("hello").unwrap(),
        None,
    );
    sent.await.unwrap();
    let key = lead.session_key().clone();
    let session = store.store().read(move |db| {
        reviewq_core::transcripts::session::load(
            db,
            &Actor::local_operator(),
            "run".parse().unwrap(),
            key,
        )
    });
    let session = session.await.unwrap();
    let offer = store.offer(lead.clone(), session, zero.clone());
    let offer = offer.await.unwrap().unwrap();
    let file = FilePosition {
        offset: 7,
        high_water: 7,
        witness: [0; 32],
    };
    let anchor = TranscriptAnchor {
        source_generation: "a".repeat(64),
        file,
    };
    let authorized = store.authorize_lease(lead.clone(), offer.clone(), anchor.clone(), None);
    authorized.await.unwrap();
    let send = store.lease(lead.clone(), offer).await.unwrap();
    assert_eq!(send.anchor, Some(anchor));
    sql(&store, "DELETE FROM polling_leases").await;
    sql(&store, "DELETE FROM outbox").await;
    sql(&store, "DELETE FROM messages").await;
    // A host on an earlier boot is proven dead, so a newer generation takes over at once, and
    // a prompt stored meanwhile binds to the running turn it reports, with one alert.
    sql(&store, "UPDATE session_presence SET seen_at_ms=1000").await;
    prompt(&store, &lead).await;
    let restarted =
        "UPDATE claude_plugin_sessions SET trust_state='trusted', host_boot='an earlier boot'";
    sql(&store, restarted).await;
    let taken_over = report(&one, 1, SessionState::Working, "turn-3");
    heartbeat(&store, &lead, taken_over).await.unwrap();
    let blocked = ("blocked".into(), Some("turn-3".into()));
    assert_eq!(shown(&store).await, blocked);
    assert!(permission_pending(&store).await);
    // Its host is this test's own process, trusted as two reports 5 seconds apart make it.
    sql(&store, "UPDATE session_presence SET seen_at_ms=1000").await;
    sql(
        &store,
        "UPDATE claude_plugin_sessions SET trust_state='trusted'",
    )
    .await;
    // A store opened moments ago has not watched long enough for silence to count, and a live
    // host proves nothing: the session is still unknown. A host process that no longer exists
    // ends it at once, and a report of its generation that outlived the process is refused.
    store.sessions().end_presences().await.unwrap();
    assert!(!ended(&store).await);
    // A link of the session needs its proof while it is unknown, and none once it is gone.
    let link = async |proof| prove(&agent, "claude:lead".parse().unwrap(), proof, true).await;
    assert!(matches!(link(None).await, Err(Error::Unauthorized)));
    sql(
        &store,
        "UPDATE claude_plugin_sessions SET host_pid=4294967295",
    )
    .await;
    store.sessions().end_presences().await.unwrap();
    assert!(ended(&store).await);
    link(None).await.unwrap();
    let late = report(&one, 2, SessionState::Working, "turn-3");
    let late = heartbeat(&store, &lead, late).await;
    assert!(matches!(late, Err(Error::StaleRevision)));
    assert!(ended(&store).await);
}

/// A hand-over left as an earlier plugin's `uncertain` report leaves it, and as the schema step
/// converts such a message: authorized, the message being delivered, past its claim time. An
/// offer to the same plugin reads the transcript, here one that cannot be read, so it is drawn
/// and read again later, and nothing fails.
#[tokio::test]
async fn an_unreported_hand_over_past_its_claim_time_is_read_by_the_next_offer() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
    let (store, lead, session, _) = handed_over(folder.path()).await;
    sql(&store, "UPDATE outbox SET due_at_ms=0").await;
    let offered = store.offer(lead, session, "0".repeat(32)).await.unwrap();
    assert_eq!(offered, None);
    let read = "SELECT m.state, m.outcome_detail, o.retry_count, o.due_at_ms>0 FROM messages m
        JOIN outbox o ON o.delivery_id=m.message_id";
    let read = store.store().read(move |db| {
        Ok::<_, Error>(db.query_row(read, [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?)
    });
    let shown: (String, Option<String>, i64, bool) = read.await.unwrap();
    assert_eq!(shown, ("dispatching".into(), Some("held".into()), 1, true));
}

/// A hand-over whose plugin is gone, past its claim time, with its process gone and its
/// transcript unreadable, ends rejected without proof, and the pass goes on.
#[tokio::test]
async fn a_gone_process_whose_transcript_cannot_be_read_ends_its_hand_over() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
    let (store, ..) = handed_over(folder.path()).await;
    sql(
        &store,
        "UPDATE outbox SET due_at_ms=0;
         UPDATE session_presence SET seen_at_ms=1000;
         UPDATE claude_plugin_sessions SET trust_state='trusted', host_boot='an earlier boot';",
    )
    .await;
    let agent = "claude".parse().unwrap();
    settle_unattended(&store, &agent).await.unwrap();
    let read = store.store().read(|db| {
        Ok::<_, Error>(db.query_row("SELECT state FROM messages", [], |row| row.get(0))?)
    });
    let state: String = read.await.unwrap();
    assert_eq!(state, "rejected");
}

/// A store with the Claude lead's plugin live and idle in generation zero, and one message
/// handed over to it under an authorized lease.
async fn handed_over(
    folder: &std::path::Path,
) -> (Core, LeadTarget, TranscriptSession, LeaseOffer) {
    let store = open(folder.join("reviewq.sqlite3")).await;
    let presence = "INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,
        turn_id) VALUES('claude:lead',printf('%032d',0),1,1000,'turn-1');
        INSERT INTO claude_plugin_sessions(session_key,latest_prompt_manual,proof_sha256)
        VALUES('claude:lead',0,zeroblob(32))";
    sql(&store, presence).await;
    let lead = store
        .store()
        .read(|db| Ok::<_, Error>(lead_for_run(db, &"run".parse().unwrap())?.unwrap()));
    let lead = lead.await.unwrap();
    let zero = "0".repeat(32);
    let idle = report(&zero, 2, SessionState::Idle, "turn-1");
    heartbeat(&store, &lead, idle).await.unwrap();
    let sessions = store.sessions();
    let sent = sessions.send_to_lead(
        Actor::local_operator(),
        "run".parse().unwrap(),
        None,
        "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        MessageBody::new("hello").unwrap(),
        None,
    );
    sent.await.unwrap();
    let key = lead.session_key().clone();
    let session = store.store().read(move |db| {
        reviewq_core::transcripts::session::load(
            db,
            &Actor::local_operator(),
            "run".parse().unwrap(),
            key,
        )
    });
    let session = session.await.unwrap();
    let offer = store.offer(lead.clone(), session.clone(), zero);
    let offer = offer.await.unwrap().unwrap();
    let anchor = TranscriptAnchor {
        source_generation: "a".repeat(64),
        file: FilePosition {
            offset: 7,
            high_water: 7,
            witness: [0; 32],
        },
    };
    let authorized = store.authorize_lease(lead.clone(), offer.clone(), anchor, None);
    authorized.await.unwrap();
    (store, lead, session, offer)
}

/// Opens the store with every agent absent and, on a fresh database, registers one Claude
/// lead on one review.
async fn open(path: std::path::PathBuf) -> Core {
    let store = Core::open(Options {
        database: AbsolutePath::from_canonical(path).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: crate::AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    let http = Arc::new(HttpClient::new().unwrap());
    let agents = AgentRegistry::new(absent_agents(&store));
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
        agents.unwrap(),
        GitHostingRegistry::new(&[], &hosting).unwrap(),
        IssueTrackerRegistry::new(&[], &trackers).unwrap(),
    );
    store.install_providers(registries.unwrap()).unwrap();
    sql(
        &store,
        "INSERT INTO settings_projects VALUES('https://git.example',1);
         INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
           VALUES('review','https://git.example',1,7,'billing/api','Bound invoice retries',printf('%040d',0),'open',0);
         INSERT INTO runs VALUES('run','review','claude:lead',0);
         INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
           delivery,reports_presence,run_activity_holds_messages)
           VALUES('claude:lead','run','claude',CAST('/claude' AS BLOB),'lead',CAST('/work' AS BLOB),'idle',
           'polling',1,0);",
    )
    .await;
    store
}

async fn sql(store: &Core, sql: &'static str) {
    store
        .store()
        .write(move |tx| Ok::<_, Error>(tx.execute_batch(sql)?))
        .await
        .unwrap();
}

async fn prompt(store: &Core, lead: &LeadTarget) {
    let write = permission(lead.session_key());
    store.permission(lead.clone(), write).await.unwrap();
}

async fn finish(store: &Core, lead: &LeadTarget, turn: &str, normal: bool) {
    let (turn, generation) = (turn.parse().unwrap(), "0".repeat(32));
    let result = TurnResult {
        turn,
        generation,
        normal,
    };
    let write = turn_ended(lead.session_key());
    store
        .record_turn(lead.clone(), result, write)
        .await
        .unwrap();
}

async fn heartbeat(store: &Core, lead: &LeadTarget, report: ClaudeReport) -> Result<(), Error> {
    report.validate()?;
    let (report, steps) = report.into_steps(lead.session_key());
    let reported = store.report(lead.clone(), report, steps);
    reported.await.map(|_| ())
}

/// A report of `generation` naming `turn` at step 3, from this test's own process.
fn report(generation: &str, sequence: u64, phase: SessionState, turn: &str) -> ClaudeReport {
    ClaudeReport {
        generation: generation.into(),
        sequence,
        activity: Some(SessionActivity {
            phase,
            has_questions: false,
        }),
        turn: Some(turn.parse().unwrap()),
        step: Some(3),
        question_id: None,
        latest_prompt: None,
        latest_prompt_turn: None,
        latest_prompt_manual: false,
        model: None,
        effort: None,
        host: ClaudeHost::of(std::process::id()),
        proof: [0; 32],
        stop: None,
    }
}

/// Whether the lead's stored state says a permission prompt waits, as the stop gate reads it.
async fn permission_pending(store: &Core) -> bool {
    let sql = "SELECT permission_pending FROM sessions WHERE session_key='claude:lead'";
    let read = store
        .store()
        .read(move |db| Ok::<_, Error>(db.query_row(sql, [], |row| row.get(0))?));
    read.await.unwrap()
}

/// Whether the lead's presence is stored as ended.
async fn ended(store: &Core) -> bool {
    let sql = "SELECT seen_at_ms=0 FROM session_presence WHERE session_key='claude:lead'";
    let read = store
        .store()
        .read(move |db| Ok::<_, Error>(db.query_row(sql, [], |row| row.get(0))?));
    read.await.unwrap()
}

/// The lead's shown activity and the turns of its permission alerts.
async fn shown(store: &Core) -> (String, Option<String>) {
    let shown = store.store().read(|db| {
        let sql = "SELECT state, (SELECT group_concat(event_ref) FROM notifications
            WHERE kind='agent_permission') FROM sessions WHERE session_key='claude:lead'";
        Ok::<_, Error>(db.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
    });
    shown.await.unwrap()
}
