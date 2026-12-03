use std::io::Write;
use std::sync::atomic::AtomicBool;

use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::read::final_response;

use super::CODEX;

#[test]
fn selects_only_the_last_proven_final_response() {
    let mut source = FileSource {
        file: tempfile::tempfile().unwrap(),
        format: &CODEX,
        session_id: "target".parse().unwrap(),
        fingerprint: [0; 32],
        root_session: None,
        path: "unused".into(),
    };
    let write = |file: &mut std::fs::File, item: serde_json::Value, thread: &str| {
        writeln!(
            file,
            "{}",
            serde_json::json!({"type":"event_msg","payload":{
                "type":"item_completed","turn_id":"turn","thread_id":thread,"item":item,
            }})
        )
        .unwrap();
    };
    write(
        &mut source.file,
        serde_json::json!({"type":"AgentMessage","id":"earlier","text":"preview","phase":"commentary"}),
        "target",
    );
    let cancel = AtomicBool::new(false);
    assert!(final_response(&source, &cancel).unwrap().entry.is_none());
    write(
        &mut source.file,
        serde_json::json!({"type":"AgentMessage","id":"response","text":"final result","phase":"final_answer"}),
        "target",
    );
    write(
        &mut source.file,
        serde_json::json!({"type":"AgentMessage","id":"later","text":"preview","phase":"commentary"}),
        "target",
    );
    write(
        &mut source.file,
        serde_json::json!({"type":"AgentMessage","id":"async","text":"question","phase":"final_answer","delivery":"async"}),
        "target",
    );
    write(
        &mut source.file,
        serde_json::json!({"type":"AgentMessage","id":"other","text":"wrong session","phase":"final_answer"}),
        "other",
    );
    let result = final_response(&source, &cancel).unwrap().entry.unwrap();
    assert_eq!(result.id.as_str(), "response");
    assert_eq!(result.text, "final result");
}
