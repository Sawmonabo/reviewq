//! The program's hidden commands: `internal mcp-headers`, `internal verify-bundle` and
//! `start-door`. Each agent's own hidden commands are added to `internal` from its
//! registration (`cli.rs`).
//!
//! `reviewq start-door` answers one connection to the start door. systemd holds the start port
//! on `reviewq-start.socket`, accepts each connection and runs this with the connection as
//! standard input. It answers one HTTP/1 request and, for a valid start, asks systemd to start
//! `reviewq.service`. Only the stopped page's Start button counts as a start: a `POST /start`
//! addressed to the start port from the dashboard's own origin. It sends no CORS headers,
//! since the page sends the request with `mode: "no-cors"` and never reads the answer. It
//! reads no settings, store or install state, and writes nothing to standard output; its reply
//! goes out over the connection.

use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::Response;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use reviewq_daemon::{agent_key, runtime_settings};
use reviewq_platform::systemd;
use reviewq_utils::text::with_full_stop;

use crate::install::bundle::Bundle;
use crate::service;

/// How long the start door's request headers may take to arrive.
const HEADERS: Duration = Duration::from_secs(2);
/// How long the whole start door connection may take.
const CONNECTION: Duration = Duration::from_secs(5);

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// `internal mcp-headers`: prints the headers an agent host's MCP client sends to the service
/// of the data directory `data_dir`, with the agent key.
pub(crate) fn mcp_headers(data_dir: &Path) -> Result<(), Failure> {
    let headers = agent_key::headers(data_dir)?;
    println!("{headers}");
    Ok(())
}

/// `internal verify-bundle`: checks the release folder at `path` and prints its version and
/// ID.
pub(crate) fn verify_bundle(path: &Path) -> Result<(), Failure> {
    let bundle = Bundle::read(path)?;
    println!("{} {}", bundle.manifest.version, bundle.id);
    Ok(())
}

/// `start-door`: answers the connection on standard input. Fails only when standard input is
/// not a TCP connection; a stray or invalid request, or a failed start, still exits with
/// status 0.
pub(crate) async fn start_door() -> Result<(), Failure> {
    let stream = std::net::TcpStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let door_port = stream
        .local_addr()
        .map_err(|_| "The start door's standard input is not a TCP connection.")?
        .port();
    let Some(browser_port) = runtime_settings::browser_port(door_port) else {
        return Ok(());
    };
    stream.set_nonblocking(true)?;
    let stream = tokio::net::TcpStream::from_std(stream)?;
    let started = Arc::new(AtomicBool::new(false));
    let recorded = started.clone();
    let router = start_router(browser_port, door_port).layer(axum::middleware::map_response(
        move |response: Response| {
            let recorded = recorded.clone();
            async move {
                if response.status() == StatusCode::NO_CONTENT {
                    recorded.store(true, Ordering::Release);
                }
                response
            }
        },
    ));
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS)
        .keep_alive(false);
    let connection =
        builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(router));
    let _ = tokio::time::timeout(CONNECTION, connection).await;
    if started.load(Ordering::Acquire)
        && let Err(error) = systemd::start_without_waiting(service::UNIT).await
    {
        eprintln!(
            "The start door could not start ReviewQ. {}",
            with_full_stop(&error.to_string())
        );
    }
    Ok(())
}

/// The start door's router: `204` for a valid start, `404` for anything else. A start is
/// valid when it is `POST /start` with exactly one Host, `127.0.0.1:<start_port>`, and exactly
/// one Origin, `http://127.0.0.1:<browser_port>`.
fn start_router(browser_port: u16, start_port: u16) -> Router {
    let host = format!("127.0.0.1:{start_port}");
    let origin = format!("http://127.0.0.1:{browser_port}");
    Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let valid = method == Method::POST
            && uri.path() == "/start"
            && uri.query().is_none()
            && only(&headers, header::HOST, &host)
            && only(&headers, header::ORIGIN, &origin);
        async move {
            if valid {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::NOT_FOUND
            }
        }
    })
}

fn only(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().is_some_and(|value| value == expected) && values.next().is_none()
}
