use reviewq_protocol::api::changes::DiscussionResolution;
use reviewq_protocol::api::followups::MonitorState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{NoteId, UserId};
use reviewq_protocol::ids::{ReportHash, ReviewId, RunId, SubmissionId};

use super::commands::monitor_digest;
use super::observations::fingerprint;
use super::{MonitorCommand, MonitorRequest, Selection};
use crate::providers::git_hosting::provider::{WorkflowDiscussion, WorkflowNote};

/// Both stored digests keep the value they had when these IDs were numbers, an ID that is not
/// a canonical decimal takes its own framed bytes, and IDs order the same in Rust and in SQL.
#[test]
fn text_ids_keep_stored_digests_and_numeric_order() {
    let hash = |byte: char| ReportHash::new(&byte.to_string().repeat(64)).unwrap();
    let note = |id: &str, author: &str, body: char| WorkflowNote {
        id: NoteId::new(id).unwrap(),
        author: UserId::new(author).unwrap(),
        body_hash: hash(body),
        positioned_head: None,
        created_at_ms: 1,
    };
    let discussion = WorkflowDiscussion {
        id: "d1".into(),
        root_note_id: Some(NoteId::new("5").unwrap()),
        resolved_by: None,
        resolution: DiscussionResolution::Resolved,
        notes: vec![
            note("9223372036854775807", "1000000000000000001", 'd'),
            note("1234567890", "2000000001", 'c'),
            note("5", "3", 'a'),
            note("42", "17", 'b'),
        ],
    };
    assert_eq!(
        fingerprint(&discussion).as_str(),
        "7a2a371a0da9dab89c4e8e404c6b9b8a141599fc877a5452247df3b22d39613a"
    );

    let request = MonitorRequest {
        review: ReviewId::new("rev-1").unwrap(),
        submission: SubmissionId::new("sub-1").unwrap(),
        expected_generation: Some(Revision::try_from(3_u64).unwrap()),
        command: MonitorCommand::Configure {
            run: RunId::new("run-1").unwrap(),
            state: MonitorState::Enabled,
            selections: vec![Selection {
                discussion_id: "d1".into(),
                original_note_ids: ["9223372036854775807", "5", "42", "1234567890"]
                    .map(|id| NoteId::new(id).unwrap())
                    .into(),
                finding_ids: vec!["F-01".into()],
            }],
        },
        original: None,
    };
    let hex: String = monitor_digest(&request)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        hex,
        "98aee6bbc2f5acee4849253da2dc84471539cea9da75a09cb14d99eacc33c313"
    );

    let framed = |text: &str| {
        let mut bytes = Vec::new();
        NoteId::new(text)
            .unwrap()
            .hash_input(|part| bytes.extend_from_slice(part));
        bytes
    };
    assert_eq!(framed("010"), b"\xff\0\0\0\0\0\0\0\x03010");
    assert_eq!(
        framed("R_kgDOJx0aBQ"),
        b"\xff\0\0\0\0\0\0\0\x0cR_kgDOJx0aBQ"
    );

    let mut ids = ["R_kg", "10", "9"].map(|id| NoteId::new(id).unwrap());
    ids.sort();
    assert_eq!(ids.each_ref().map(NoteId::as_str), ["9", "10", "R_kg"]);
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let sorted = db
        .prepare(
            "SELECT column1 FROM (VALUES ('R_kg'),('10'),('9'))
             ORDER BY length(column1),column1",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(sorted, ["9", "10", "R_kg"]);
}
