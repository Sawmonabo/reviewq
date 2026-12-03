use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Url;
use reqwest::header::HeaderMap;
use reviewq_protocol::ids::ProviderId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::{Instant, timeout};

use super::{HttpClient, Request};
use crate::Error;
use crate::error::{ProblemKind, ProviderProblem};
use crate::providers::ProviderTexts;

/// A provider whose sentences name no service.
static TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("example"),
    sentence: |_, _| Cow::Borrowed("The example service refused the request."),
};

/// A service that sends its rate-limit window on every answer. A 502 must not pause the
/// origin until that window resets, and a 200 that spends the window's last request must.
#[tokio::test]
async fn rate_window_pauses_only_when_spent() {
    let window = window(600);
    let (url, served) = serve(vec![
        format!("HTTP/1.1 502 Bad Gateway\r\n{window}ratelimit-remaining: 1999\r\n"),
        format!("HTTP/1.1 200 OK\r\n{window}ratelimit-remaining: 0\r\n"),
    ])
    .await;
    let client = HttpClient::new().unwrap();

    let (_, body) = client.bounded(request(url.clone()), 64).await.unwrap();
    assert_eq!(body, b"{}");
    assert_eq!(served.load(Ordering::SeqCst), 2);
    assert!(client.paused_for(&url) > Duration::from_secs(500));

    let waited = client.bounded(request(url), 64).await;
    let Some(Error::Provider(ProviderProblem {
        provider,
        kind: ProblemKind::RateLimited,
        retry_after: Some(left),
        ..
    })) = waited.err()
    else {
        panic!("the paused call did not fail with the provider's wait and its length");
    };
    assert_eq!(provider.as_str(), "example");
    assert!(left > Duration::from_secs(500));
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

/// A quota field that names a used-up quota pauses its origin, and calls that wait out that
/// pause hold none of the four shared permits, so a call to another origin goes out at once.
#[tokio::test]
async fn paused_origin_holds_no_permit() {
    let (quota, _) = serve(vec![
        "HTTP/1.1 200 OK\r\nratelimit: \"burst-based\";r=90;t=1, \"global-app-quota\";r=0;t=10\r\n"
            .into(),
    ])
    .await;
    let (other, served) = serve(vec!["HTTP/1.1 200 OK\r\n".into()]).await;
    let client = Arc::new(HttpClient::new().unwrap());
    client.bounded(request(quota.clone()), 64).await.unwrap();
    assert!(client.paused_for(&quota) > Duration::from_secs(5));
    let waiting: Vec<_> = (0..6)
        .map(|_| {
            let (client, url) = (client.clone(), quota.clone());
            tokio::spawn(async move { client.bounded(request(url), 64).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = Instant::now();
    timeout(Duration::from_secs(2), client.bounded(request(other), 64))
        .await
        .expect("the other origin waited behind the paused one")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(served.load(Ordering::SeqCst), 1);
    assert!(waiting.iter().all(|call| !call.is_finished()));
    waiting.iter().for_each(|call| call.abort());
}

/// A GET of `url` for the test provider, with no headers, lease or gateway.
fn request(url: Url) -> Request<'static> {
    Request {
        texts: &TEXTS,
        url,
        headers: HeaderMap::new(),
        lease: None,
        gateway: None,
    }
}

/// Rate-limit window headers with a reset `seconds` from now.
fn window(seconds: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let reset = now.as_secs() + seconds;
    format!("ratelimit-limit: 2000\r\nratelimit-reset: {reset}\r\n")
}

/// Serves each status line and headers in `answers` once, in order, with a `{}` JSON body,
/// on a loopback origin of its own. Returns a URL there and the count of requests served.
async fn serve(answers: Vec<String>) -> (Url, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://{address}/api/v4/user")).unwrap();
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    tokio::spawn(async move {
        for answer in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            count.fetch_add(1, Ordering::SeqCst);
            let reply = format!(
                "{answer}content-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (url, served)
}
