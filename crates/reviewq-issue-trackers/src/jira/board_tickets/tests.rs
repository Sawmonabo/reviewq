use std::collections::BTreeMap;
use std::sync::Arc;

use reviewq_core::providers::connections::{Connection, SecretToken};
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::provider::BoardScope;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::providers::paging::Position;
use reviewq_core::settings::workspace::BoardSelectionDraft;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::ProviderId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::client::{Jira, Site};
use super::super::list_end::TokenTrail;
use super::{TicketPlace, TicketRoute};

/// Jira at `origin` as a test site reads it.
fn site(origin: String) -> Jira {
    let connection = Connection {
        provider: ProviderId::new("jira").unwrap(),
        origin,
        fields: BTreeMap::from([
            ("email".to_owned(), "reader@example.com".to_owned()),
            ("token_type".to_owned(), "unscoped".to_owned()),
        ]),
    };
    let services = IssueTrackerServices {
        http: Arc::new(HttpClient::new().unwrap()),
        validation: true,
    };
    Jira::open(
        Site::parse(&connection, true).unwrap(),
        &SecretToken::new("token".to_owned()).unwrap(),
        "23ae2c54-79f4-5df1-a63f-a66a5faf424f",
        &services,
        None,
    )
    .unwrap()
}

/// Board 31 in status 3, with `keys` as its project keys.
fn board(keys: &[&str]) -> BoardScope {
    BoardScope {
        selection: BoardSelectionDraft {
            scope_id: "scope".to_owned(),
            board_id: "31".parse().unwrap(),
            enabled: true,
            projects: Vec::new(),
            statuses: vec!["3".parse().unwrap()],
            ticket_project_keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            filter: None,
            estimate_field: None,
        },
        label: "Board".to_owned(),
        board_type: BoardType::Kanban,
    }
}

/// A board of 8,192 tickets is read by its own list's tokens to the end, as the base read it:
/// 82 pages of 100, whether or not the board names project keys. A count of tickets read never
/// moves the reader to another route.
#[tokio::test]
async fn a_board_of_more_than_five_thousand_tickets_is_read_by_its_tokens() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            let line = String::from_utf8_lossy(&request);
            let page: usize = line.split("nextPageToken=t").nth(1).map_or(0, |rest| {
                rest.split(['&', ' ']).next().unwrap().parse().unwrap()
            });
            let rows: Vec<_> = (page * 100..(page * 100 + 100).min(8_192))
                .map(|index| {
                    format!(
                        r#"{{"key":"RQ-{}","fields":{{"summary":"Row","project":{{"key":"RQ"}},"status":{{"id":"3","name":"Review"}}}}}}"#,
                        index + 1
                    )
                })
                .collect();
            let next = if (page + 1) * 100 < 8_192 {
                format!(r#","nextPageToken":"t{}""#, page + 1)
            } else {
                String::new()
            };
            let body = format!(r#"{{"issues":[{}]{next}}}"#, rows.join(","));
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let jira = site(origin);
    for keys in [&[][..], &["RQ"][..]] {
        let board = board(keys);
        let (mut pages, mut tickets, mut next) = (0, 0, None);
        loop {
            let page = jira.issue_page(&board, None, next, 100).await.unwrap();
            pages += 1;
            tickets += page.items.len();
            let Some(position) = page.continuation else {
                break;
            };
            next = Some(position);
        }
        assert_eq!((pages, tickets), (82, 8_192));
    }
}

/// A route bound by the last key read moves on when Jira answers with that same key last, as
/// a site that does not compare `key >` as asked would: the reader goes on to the next project
/// instead of asking for the same page again.
#[tokio::test]
async fn a_key_bound_that_does_not_move_goes_on_to_the_next_project() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let answers = [
        r#"{"filter":{"id":"900"}}"#,
        r#"{"issues":[{"key":"RQ-5","fields":{"project":{"key":"RQ"},"status":{"id":"3","name":"Review"}}}]}"#,
    ];
    tokio::spawn(async move {
        for body in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let jira = site(origin);
    let board = board(&["RQ", "QA"]);
    let place = TicketPlace {
        route: TicketRoute::Keys {
            project: 0,
            after: Some("RQ-5".to_owned()),
        },
        trail: TokenTrail::default(),
        filter: None,
    };
    let page = jira
        .issue_page(&board, None, Some(Position::new(&place).unwrap()), 100)
        .await
        .unwrap();
    let next: TicketPlace = page.continuation.unwrap().read().unwrap();
    assert!(matches!(
        next.route,
        TicketRoute::Keys {
            project: 1,
            after: None
        }
    ));
}
