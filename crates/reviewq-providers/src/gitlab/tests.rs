use std::sync::{Arc, Mutex};

use reviewq_domain::identity::ProjectId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{GitLab, Listing};
use crate::http::SourceNetwork;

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
/// instead, until the read has passed the 100 rows that page held, and GitLab's clock is read
/// from its answer. Once past them, the read asks for pages of 100 again.
#[tokio::test]
async fn a_page_past_the_body_limit_is_read_in_smaller_pages() {
    let row = concat!(
        r#"[{"id":31,"project_id":7,"iid":3,"title":"RQ-41 Export","state":"merged","#,
        r#""updated_at":"2026-11-01T00:00:00.000Z","source_branch":"rq-41"}]"#
    );
    let json = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n";
    let rows = format!(
        "{json}date: Sun, 01 Nov 2026 00:00:00 GMT\r\ncontent-length: {}\r\n\r\n{row}",
        row.len()
    );
    let (origin, requests) = serve(vec![
        format!("{json}content-length: 9437184\r\n\r\n"),
        rows.clone(),
        rows,
    ])
    .await;
    let profile = tempfile::tempdir().unwrap();
    let gitlab = GitLab::new(
        &origin,
        None,
        profile.path().to_owned(),
        Arc::new(SourceNetwork::new().unwrap()),
    )
    .unwrap();
    let project = ProjectId::try_from(7_u64).unwrap();
    let page = gitlab
        .merge_request_rows(project, "all", Listing::UpdatedFrom(None), 0, None)
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 1);
    assert!(!page.more);
    assert_eq!(page.answered_at_ms, Some(1_793_491_200_000));
    assert_eq!(page.smaller, Some((100, 100)));
    let past = gitlab
        .merge_request_rows(
            project,
            "all",
            Listing::UpdatedFrom(None),
            0,
            Some((100, 0)),
        )
        .await
        .unwrap();
    assert_eq!(past.smaller, None);
    let requests = requests.lock().unwrap();
    assert!(requests[0].contains("page=1&per_page=100&"), "{requests:?}");
    assert!(requests[1].contains("page=1&per_page=20&"), "{requests:?}");
    assert!(requests[2].contains("page=1&per_page=100&"), "{requests:?}");
}
