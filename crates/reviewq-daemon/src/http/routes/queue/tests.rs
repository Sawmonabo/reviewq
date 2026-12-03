use std::sync::Arc;

use reviewq_core::providers::git_hosting::provider::GitHostingIdKind;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::ids::ProviderIds;
use reviewq_core::providers::issue_trackers::provider::IssueTrackerIdKind;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_protocol::api::followups::Selection;
use reviewq_protocol::api::queue::sprints::LoadSprintsRequest;
use reviewq_protocol::api::settings::CheckoutSkillsRequest;
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::ids::provider::UserId;
use serde_json::json;

/// The built Git host's and issue tracker's reading of an ID at each kind of request field: a
/// body field, a queue query value, a sprint pair, a settings `ResourceId` and a selected note.
/// Each is read as the request's decoder, then the provider check its handler runs first.
#[test]
fn odd_id_texts_are_refused_where_they_were() {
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
    let read = |text: &str| -> [Option<String>; 5] {
        let body = serde_json::from_value::<CheckoutSkillsRequest>(json!({
            "expectedRevision": "1",
            "connection": {"provider": "gitlab", "values": {"origin": "https://gitlab.example.com"}},
            "token": {"action": "keep"},
            "projectId": text,
            "checkout": "/tmp",
            "agent": "codex",
        }))
        .ok()
        .filter(|request| {
            ids.exact_hosting(GitHostingIdKind::Project, request.project_id.as_str())
                .is_ok()
        })
        .map(|request| request.project_id.to_string());
        let value = url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let query = super::parse_queue_query(ids, &format!("boardId={value}"))
            .ok()
            .map(|request| request.board_ids[0].to_string());
        let pair = serde_json::from_value::<LoadSprintsRequest>(json!({
            "expectedRevision": "1",
            "pairs": [{"boardId": text, "sprintId": "5"}],
        }))
        .ok()
        .filter(|request| {
            let pair = &request.pairs[0];
            ids.exact_tracker(IssueTrackerIdKind::Board, pair.board_id.as_str())
                .and_then(|()| {
                    ids.exact_tracker(IssueTrackerIdKind::Sprint, pair.sprint_id.as_str())
                })
                .is_ok()
        })
        .map(|request| request.pairs[0].board_id.to_string());
        // An additional reviewer, read as the settings draft reads it.
        let resource = ResourceId::new(text)
            .ok()
            .and_then(|id| {
                ids.hosting::<UserId>(GitHostingIdKind::User, id.as_str())
                    .ok()
            })
            .map(|reviewer| reviewer.to_string());
        let note = serde_json::from_value::<Selection>(json!({
            "discussionId": "d1",
            "originalNoteIds": [text],
        }))
        .ok()
        .filter(|selection| {
            selection.original_note_ids.iter().all(|id| {
                ids.exact_hosting(GitHostingIdKind::Note, id.as_str())
                    .is_ok()
            })
        })
        .map(|selection| selection.original_note_ids[0].to_string());
        [body, query, pair, resource, note]
    };
    let seven = || Some("7".to_owned());
    // Only a settings `ResourceId` reads `+7` and `007` as 7; 0 and 2^63 are now refused there
    // too, before any connection is checked.
    let expected = [
        ("7", [seven(), seven(), seven(), seven(), seven()]),
        ("+7", [None, None, None, seven(), None]),
        ("007", [None, None, None, seven(), None]),
        ("0", [None, None, None, None, None]),
        ("9223372036854775808", [None, None, None, None, None]),
        ("abc", [None, None, None, None, None]),
        ("", [None, None, None, None, None]),
    ];
    for (text, answer) in expected {
        assert_eq!(read(text), answer, "{text:?}");
    }
}
