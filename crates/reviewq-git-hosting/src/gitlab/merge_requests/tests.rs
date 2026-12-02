use std::sync::{Arc, Mutex};

use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::providers::http::HttpClient;
use reviewq_protocol::ids::provider::ProjectId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::client::GitLab;

/// GitLab answers each request with the next of `answers`, a status line and headers; it
/// keeps the request lines it was sent.
async fn serve(answers: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        for answer in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            let line = String::from_utf8_lossy(&request);
            seen.lock()
                .unwrap()
                .push(line.lines().next().unwrap().to_owned());
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    (origin, requests)
}

/// A page of 100 merge requests with descriptions near GitLab's 1 MB limit is past the body
/// limit, and every later read would ask for the same page: the list is read in pages of 20
/// instead, until the read has passed the 100 rows that page held, and then in pages of 100
/// again. Each page of 20 after the first holds the last row of the one before it again.
#[tokio::test]
async fn a_page_past_the_body_limit_is_read_in_smaller_pages() {
    let json = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n";
    let page = |start: usize, len: usize, more: bool| {
        let rows: Vec<_> = (start..start + len)
            .map(|index| {
                format!(
                    concat!(
                        r#"{{"id":{index},"project_id":7,"iid":{iid},"title":"RQ-41 Export","#,
                        r#""state":"merged","#,
                        r#""updated_at":"2026-11-01T00:{minute:02}:{second:02}Z","#,
                        r#""source_branch":"rq-41"}}"#
                    ),
                    index = index + 1,
                    iid = 1_000 - index,
                    minute = index / 60,
                    second = index % 60,
                )
            })
            .collect();
        let body = format!("[{}]", rows.join(","));
        let next = if more { "x-next-page: 2\r\n" } else { "" };
        format!(
            "{json}date: Sun, 01 Nov 2026 00:00:00 GMT\r\n{next}content-length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let mut answers = vec![format!("{json}content-length: 9437184\r\n\r\n")];
    answers.extend((0..6).map(|read| page(read * 19, 20, true)));
    answers.push(page(6 * 19, 1, false));
    let (origin, requests) = serve(answers).await;
    let scratch_dir = tempfile::tempdir().unwrap();
    let services = GitHostingServices {
        http: Arc::new(HttpClient::new().unwrap()),
        scratch_dir: scratch_dir.path().to_owned(),
        validation: true,
        is_key: Arc::new(|_| false),
    };
    let gitlab = GitLab::open(&origin, "test-token", &services).unwrap();
    let project = ProjectId::try_from(7_u64).unwrap();
    let mut seek = UpdateSeek::new(None);
    let mut first = None;
    loop {
        let (page, next) = gitlab.seek_rows(project, "all", seek).await.unwrap();
        first.get_or_insert(page.answered_at_ms);
        seek = next;
        if !page.more {
            break;
        }
    }
    assert_eq!(first, Some(Some(1_793_491_200_000)));
    let sizes: Vec<_> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|line| {
            line.split("per_page=")
                .nth(1)
                .unwrap()
                .split('&')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(sizes, ["100", "20", "20", "20", "20", "20", "20", "100"]);
}
