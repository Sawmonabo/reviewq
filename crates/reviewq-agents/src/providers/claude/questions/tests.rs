use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity, SessionTarget};
use reviewq_core::providers::agents::services::AgentStore;
use reviewq_core::sessions::{HeldQuestion, QuestionAccess};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::{Core, Error, Options};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_utils::fs::AbsolutePath;

use crate::providers::claude::Claude;
use crate::providers::claude::descriptor::DESCRIPTOR;

const INPUT: &[u8] =
    br#"{"questions":[{"header":"Scope","question":"Which?","options":[{"label":"A"},{"label":"B"}]}]}"#;

/// Eight questions in one session, each answered here and each answer still being sent, fill
/// the session's limit, so a ninth is refused while those answers may still land. Once the
/// session's presence shows a later turn, those answers have ended, and the ninth question
/// opens: the ask itself ends them first, with no read of the list between.
#[tokio::test]
async fn a_ninth_question_opens_once_the_answers_being_sent_have_ended() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let home = folder.join("claude");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let core = Core::open(Options {
        database: AbsolutePath::from_canonical(folder.join("reviewq.sqlite3")).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: crate::AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    let place = home.as_os_str().as_bytes().to_vec();
    core.store()
        .write(move |tx| {
            tx.execute_batch(
                "INSERT INTO settings_projects VALUES('https://git.example',1);
                 INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,
                   state,updated_at_ms)
                   VALUES('review','https://git.example',1,7,'billing/api','Retries',
                   printf('%040d',0),'open',0);
                 INSERT INTO runs VALUES('run','review','claude:lead',0);",
            )?;
            tx.execute(
                "INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
                   delivery,reports_presence,run_activity_holds_messages)
                 VALUES('claude:lead','run','claude',?1,'lead',?1,'working','polling',1,0)",
                [place],
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    let claude = Claude::new(home.clone(), AgentStore::new(&core)).unwrap();
    let home = AbsolutePath::from_canonical(home).unwrap();
    let session = TranscriptSession {
        target: SessionTarget::new(
            "review".parse().unwrap(),
            "run".parse().unwrap(),
            "claude:lead".parse().unwrap(),
        ),
        binding: AgentBinding::new(
            AgentIdentity::new(
                DESCRIPTOR.provider_id().unwrap(),
                home.clone(),
                "00000000-0000-4000-8000-000000000001".parse().unwrap(),
            ),
            home,
        ),
        source: None,
        parent: None,
    };
    let access = QuestionAccess::new(
        Actor::agent_session(session.binding.identity().clone()),
        session,
        core.clone(),
    );
    let held = |index: usize| HeldQuestion {
        generation: "0".repeat(32),
        turn: "turn-1".parse().unwrap(),
        assistant: format!("assistant-{index}").parse().unwrap(),
        call: format!("call-{index}").parse().unwrap(),
    };

    let mut open = Vec::new();
    for index in 0..8 {
        open.push(
            claude
                .watch_question(&access, held(index), INPUT)
                .await
                .unwrap(),
        );
    }
    for question in claude.questions.0.lock().unwrap().iter_mut() {
        question.form.state = QuestionState::Submitting;
        question.callback = None;
    }
    let refused = claude.watch_question(&access, held(8), INPUT).await;
    assert!(
        matches!(refused, Err(Error::Busy)),
        "answers that may still land did not count"
    );

    core.store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,turn_id)
                 VALUES('claude:lead',printf('%032d',0),1,
                   CAST(unixepoch('subsec')*1000 AS INTEGER),'turn-2')",
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    assert!(
        claude.watch_question(&access, held(8), INPUT).await.is_ok(),
        "the ninth question was refused after the answers being sent had ended"
    );
}
