//! One authorized drawing through the installed Chromium and its matching web assets.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_core::Error;
use reviewq_protocol::ids::ReportHash;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tower_http::services::{ServeDir, ServeFile};

use super::{DrawingOutput, MAX_DRAWING_BYTES};

const JOBS: &str = "diagram-jobs";
const FONT_OBSERVATION: Duration = Duration::from_secs(120);
const PAGE: &str = "/diagram-producer.html";
const REQUEST_BYTES: usize = 256 * 1024;
const DEADLINE: Duration = Duration::from_secs(12);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

pub(crate) struct Chromium {
    executable: Option<PathBuf>,
    web: PathBuf,
    data_dir: PathBuf,
    font: Mutex<Option<(ReportHash, Instant)>>,
    disk: Arc<super::disk::Disk>,
}

impl Chromium {
    pub(crate) fn open(
        executable: Option<PathBuf>,
        web: PathBuf,
        data_dir: PathBuf,
    ) -> Option<Self> {
        reclaim_jobs(&data_dir);
        let executable =
            executable.filter(|_| web.join(&PAGE[1..]).is_file() && web.join("assets").is_dir());
        let disk = Arc::new(super::disk::Disk::open(&data_dir, executable.is_some())?);
        Some(Self {
            executable,
            web,
            data_dir,
            font: Mutex::new(None),
            disk,
        })
    }

    pub(super) fn can_draw(&self, font: Option<&ReportHash>) -> bool {
        self.executable.is_some()
            && font.is_none_or(|font| {
                self.font.lock().is_ok_and(|known| {
                    known.as_ref().is_none_or(|(current, when)| {
                        when.elapsed() >= FONT_OBSERVATION || current == font
                    })
                })
            })
    }

    pub(super) async fn draw(&self, source: String) -> Result<DrawingOutput, Error> {
        let output = self.produce(source).await?;
        if let Ok(mut known) = self.font.lock() {
            *known = Some((output.font.clone(), Instant::now()));
        }
        Ok(output)
    }

    pub(super) fn ready_font(&self, source: &ReportHash) -> Result<Option<ReportHash>, Error> {
        self.disk.font(source)
    }

    pub(super) async fn publish(
        &self,
        source: ReportHash,
        drawing: DrawingOutput,
    ) -> Result<(), Error> {
        let disk = self.disk.clone();
        tokio::task::spawn_blocking(move || disk.publish(source, drawing))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    pub(super) async fn read(&self, source: ReportHash, font: ReportHash) -> Result<String, Error> {
        let disk = self.disk.clone();
        tokio::task::spawn_blocking(move || disk.read(&source, &font))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    pub(super) async fn expire(&self) -> Result<(), Error> {
        let disk = self.disk.clone();
        tokio::task::spawn_blocking(move || disk.expire())
            .await
            .map_err(|_| Error::Unavailable)?
    }

    async fn produce(&self, source: String) -> Result<DrawingOutput, Error> {
        let executable = self.executable.as_ref().ok_or(Error::Unavailable)?;
        let jobs = super::disk::private_directory(self.data_dir.join(JOBS), true)
            .ok_or(Error::Unavailable)?;
        let profile = tempfile::Builder::new()
            .prefix("render-")
            .rand_bytes(12)
            .tempdir_in(jobs)
            .map_err(|_| Error::Unavailable)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| Error::Unavailable)?;
        let address = listener.local_addr().map_err(|_| Error::Unavailable)?;
        let input = token()?;
        let output = token()?;
        let (send, receive) = oneshot::channel();
        let job = Arc::new(Job {
            address,
            input: input.clone(),
            output: output.clone(),
            handshake: Mutex::new(Handshake::Waiting(Input { source, output }, send)),
        });
        let router = Router::new()
            .route_service(PAGE, ServeFile::new(self.web.join(&PAGE[1..])))
            .nest_service("/assets", ServeDir::new(self.web.join("assets")))
            .route("/job/input", get(input_page))
            .route(
                "/job/output",
                post(output_page).layer(DefaultBodyLimit::max(REQUEST_BYTES)),
            )
            .with_state(job.clone())
            .layer(middleware::from_fn_with_state(job, local_only));
        let server = Server(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));
        let mut child = Command::new(executable)
            .args([
                "--headless",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-extensions",
                "--disable-sync",
                "--disable-quic",
                "--disk-cache-size=1",
                "--media-cache-size=1",
                "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
                "--disable-gpu",
                "--disable-crash-reporter",
                "--disable-breakpad",
                "--no-default-browser-check",
                "--no-first-run",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            // The job listener also rejects proxy requests. Only its exact origin is direct.
            .arg(format!("--proxy-server=http://{address}"))
            .arg(format!("--proxy-bypass-list=<-loopback>;http://{address}"))
            .arg(format!("http://{address}{PAGE}#{input}"))
            .current_dir(profile.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", profile.path())
            .env("LANG", "C.UTF-8")
            .env("XDG_CONFIG_HOME", profile.path())
            .env("XDG_CACHE_HOME", profile.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::Unavailable)?;
        let group = ProcessGroup(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw),
        );
        let outcome = tokio::time::timeout(DEADLINE, async {
            tokio::select! {
                result = receive => result.unwrap_or(Err(Error::Unavailable)),
                _ = child.wait() => Err(Error::Unavailable),
            }
        })
        .await
        .unwrap_or(Err(Error::Unavailable));
        drop(server);
        if let Some(group) = group.0 {
            let _ = kill_process_group(group, Signal::TERM);
        }
        let _ = tokio::time::timeout(Duration::from_millis(750), child.wait()).await;
        drop(group);
        let _ = child.wait().await;
        outcome
    }
}

struct Server(JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ProcessGroup(Option<Pid>);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

struct Job {
    address: SocketAddr,
    input: String,
    output: String,
    handshake: Mutex<Handshake>,
}

/// Where a job's drawing, or why it failed, goes.
type Answer = oneshot::Sender<Result<DrawingOutput, Error>>;

/// Where one job's exchange with the producer page stands: its input waits to be read, then
/// its answer waits to be sent, then it is done.
enum Handshake {
    Waiting(Input, Answer),
    Sent(Answer),
    Answered,
}

impl Handshake {
    /// Hands out the input once, `410` after that.
    fn take_input(&mut self) -> Result<Input, StatusCode> {
        match std::mem::replace(self, Self::Answered) {
            Self::Waiting(input, answer) => {
                *self = Self::Sent(answer);
                Ok(input)
            }
            other => {
                *self = other;
                Err(StatusCode::GONE)
            }
        }
    }

    /// Sends the page's output once its input was read: `403` before that, `410` once
    /// answered or when the drawing no longer waits for it.
    fn answer(&mut self, output: Output) -> Result<StatusCode, StatusCode> {
        match std::mem::replace(self, Self::Answered) {
            Self::Sent(answer) => answer
                .send(output.verify())
                .map(|()| StatusCode::NO_CONTENT)
                .map_err(|_| StatusCode::GONE),
            Self::Answered => Err(StatusCode::GONE),
            waiting @ Self::Waiting(..) => {
                *self = waiting;
                Err(StatusCode::FORBIDDEN)
            }
        }
    }
}

#[derive(Serialize)]
struct Input {
    source: String,
    output: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Output {
    Ready { svg: String, font: String },
    Declined,
}

impl Output {
    fn verify(self) -> Result<DrawingOutput, Error> {
        let Self::Ready { svg, font } = self else {
            return Err(Error::InvalidRequest);
        };
        if svg.len() > MAX_DRAWING_BYTES {
            return Err(Error::InvalidRequest);
        }
        let font = font.parse().map_err(|_| Error::InvalidRequest)?;
        Ok(DrawingOutput { svg, font })
    }
}

fn reclaim_jobs(data_dir: &Path) {
    let Some(jobs) = super::disk::private_directory(data_dir.join(JOBS), false) else {
        return;
    };
    let Ok(items) = fs::read_dir(&jobs) else {
        return;
    };
    let owner = rustix::process::getuid().as_raw();
    for item in items.flatten() {
        let name = item.file_name();
        if let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix("render-"))
            && suffix.len() == 12
            && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && fs::symlink_metadata(item.path())
                .is_ok_and(|info| info.is_dir() && info.uid() == owner)
        {
            let _ = fs::remove_dir_all(item.path());
        }
    }
    let _ = fs::remove_dir(jobs);
}

async fn local_only(State(job): State<Arc<Job>>, request: Request, next: Next) -> Response {
    if request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            != Some(job.address.to_string().as_str())
        || !matches!(*request.method(), Method::GET | Method::POST)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn input_page(
    State(job): State<Arc<Job>>,
    headers: HeaderMap,
) -> Result<Json<Input>, StatusCode> {
    if !authorized(&headers, &job.input) {
        return Err(StatusCode::FORBIDDEN);
    }
    job.handshake
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .take_input()
        .map(Json)
}

async fn output_page(
    State(job): State<Arc<Job>>,
    headers: HeaderMap,
    Json(output): Json<Output>,
) -> Result<StatusCode, StatusCode> {
    if !authorized(&headers, &job.output) {
        return Err(StatusCode::FORBIDDEN);
    }
    job.handshake
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .answer(output)
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        == Some(token)
}

fn token() -> Result<String, Error> {
    let mut value = [0; 32];
    getrandom::fill(&mut value).map_err(|_| Error::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(value))
}
