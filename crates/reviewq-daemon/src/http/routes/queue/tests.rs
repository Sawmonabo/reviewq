use std::sync::Arc;

use reviewq_core::followups::command_bounds::validate;
use reviewq_core::followups::{MonitorCommand, selection};
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::ids::ProviderIds;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::settings::workspace::draft;
use reviewq_protocol::api::followups::{MonitorState, Selection};
use reviewq_protocol::ids::{ResourceId, RunId};
use serde_json::json;

/// The built Git host's and issue tracker's reading of an ID where a handler checks it itself:
/// a queue query value, a settings `ResourceId` and a selected note. Each is read as the
/// request's decoder, then through the function its handler calls.
#[test]
fn odd_id_texts_are_refused_by_the_handlers_own_checks() {
    let http = Arc::new(HttpClient::new().unwrap());
    let hosting = (reviewq_git_hosting::GIT_HOSTING_PROVIDERS[0].build)(GitHostingServices {
        http: http.clone(),
        scratch_dir: std::env::temp_dir(),
        validation: false,
        is_key: Arc::new(|_| false),
    });
    let tracker =
        (reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS[0].build)(IssueTrackerServices {
            http,
            validation: false,
        });
    let ids = ProviderIds::new(hosting.as_ref(), tracker.as_ref());
    let agents = AgentRegistry::new(Vec::new()).unwrap();
    let read = |text: &str| -> [Option<String>; 3] {
        let value = url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let query = super::parse_queue_query(ids, &format!("boardId={value}"))
            .ok()
            .map(|request| request.board_ids[0].to_string());
        // An additional reviewer, read as the settings draft reads it.
        let resource = ResourceId::new(text)
            .ok()
            .and_then(|id| draft(ids, &agents, Vec::new(), Vec::new(), vec![id]).ok())
            .map(|workspace| workspace.additional_reviewers[0].to_string());
        let note = serde_json::from_value::<Selection>(json!({
            "discussionId": "d1",
            "originalNoteIds": [text],
        }))
        .ok()
        .map(selection)
        .filter(|thread| {
            validate(
                ids,
                &MonitorCommand::Configure {
                    run: RunId::new("run-1").unwrap(),
                    state: MonitorState::Enabled,
                    selections: vec![thread.clone()],
                },
            )
            .is_ok()
        })
        .map(|thread| thread.original_note_ids[0].to_string());
        [query, resource, note]
    };
    let seven = || Some("7".to_owned());
    // Only a settings `ResourceId` reads `+7` and `007` as 7; 0 and 2^63 are now refused there
    // too, before any connection is checked.
    let expected = [
        ("7", [seven(), seven(), seven()]),
        ("+7", [None, seven(), None]),
        ("007", [None, seven(), None]),
        ("0", [None, None, None]),
        ("9223372036854775808", [None, None, None]),
        ("abc", [None, None, None]),
        ("", [None, None, None]),
    ];
    for (text, answer) in expected {
        assert_eq!(read(text), answer, "{text:?}");
    }
}
