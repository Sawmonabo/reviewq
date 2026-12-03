//! The program's client of the running service: signed control requests, bridge requests
//! after the readiness check, the HTTP client settings, and the service as an agent's
//! commands reach it.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reqwest::{Client, StatusCode};
use reviewq_core::providers::agents::commands::{
    DaemonClient, DaemonReply, DaemonRequest, RequestLimit, TerminalClaim,
};
use reviewq_daemon::endpoint::{
    ControlEndpoint, ServiceEndpoint, ServiceIdentity, has_descriptor, read_endpoint,
};
use reviewq_daemon::runtime_settings;
use reviewq_platform::browser;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{ResourceId, SessionKey};
use reviewq_protocol::reply::Success;
use reviewq_utils::text::with_full_stop;
use rustix::fs::{Mode, OFlags};
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::cli::Open;
use crate::install;

mod connect;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// The running service behind an endpoint, as an agent's install steps reach it.
pub(crate) struct Daemon(pub(crate) ServiceEndpoint);

impl DaemonClient for Daemon {
    fn post(&self, request: DaemonRequest) -> BoxFuture<'_, Result<DaemonReply, Failure>> {
        Box::pin(async move {
            let client = match request.per_try {
                RequestLimit::Client => client()?,
                RequestLimit::Within(limit) => client_with_timeout(Some(limit))?,
                RequestLimit::Unbounded => client_with_timeout(None)?,
            };
            let mut headers = self.0.bridge_headers()?;
            if let Some(proof) = &request.proof {
                (proof.add)(&mut headers, &proof.value)?;
            }
            let path = format!("/api/v1{}", request.path);
            let response = bridge_as(&client, &self.0, &path, request.body, headers).await?;
            let status = response.status().as_u16();
            let body = bounded(response, request.reply_limit).await?;
            Ok(DaemonReply { status, body })
        })
    }

    fn control_get(&self, path: &'static str) -> BoxFuture<'_, Result<Vec<u8>, Failure>> {
        Box::pin(async move {
            signed(
                &client()?,
                self.0.control(),
                "GET",
                &format!("/api/v1{path}"),
                b"",
            )
            .await
        })
    }

    fn browser_address(&self) -> Result<String, Failure> {
        Ok(self.0.control().browser().to_string())
    }
}

/// The service of the data directory `0`, as an agent's commands reach it: each call finds
/// the service again, so a command reads its own input and environment before it looks.
pub(crate) struct DataDir(pub(crate) PathBuf);

impl DataDir {
    fn daemon(&self) -> Result<Daemon, Failure> {
        Ok(Daemon(read_bridge_endpoint(&self.0)?))
    }
}

impl DaemonClient for DataDir {
    fn post(&self, request: DaemonRequest) -> BoxFuture<'_, Result<DaemonReply, Failure>> {
        Box::pin(async move { self.daemon()?.post(request).await })
    }

    fn control_get(&self, path: &'static str) -> BoxFuture<'_, Result<Vec<u8>, Failure>> {
        Box::pin(async move { self.daemon()?.control_get(path).await })
    }

    fn browser_address(&self) -> Result<String, Failure> {
        self.daemon()?.browser_address()
    }
}

/// The registered lead of an agent session, connected to the active service.
pub(crate) struct Context {
    client: Client,
    endpoint: ServiceEndpoint,
    pub(crate) session: SessionKey,
    pub(crate) call: ResourceId,
}

impl Context {
    /// Connects to the active service of the data directory `data_dir` as the registered lead
    /// of the session `claim` names. With `port`, the service must answer on that port.
    pub(crate) async fn connect(
        data_dir: &Path,
        port: Option<u16>,
        claim: TerminalClaim,
    ) -> Result<Self, Failure> {
        let endpoint = read_bridge_endpoint(data_dir)?;
        if port.is_some_and(|port| endpoint.control().browser().port() != port) {
            return Err("The active service does not match the requested isolated port.".into());
        }
        let client = client()?;
        let body = serde_json::to_vec(&claim.body)?;
        let registered = bridge(
            &client,
            &endpoint,
            &format!("/api/v1{}", claim.registration_route),
            body,
        )
        .await?;
        if !registered.status().is_success() {
            return Err(claim.unregistered.into());
        }
        let body = bounded(registered, 8192).await?;
        let session = serde_json::from_slice::<Success<Registration>>(&body)?
            .data
            .lead_session_key;
        Ok(Self {
            client,
            endpoint,
            session,
            call: claim.call,
        })
    }

    pub(crate) async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &[u8],
    ) -> Result<T, ReplyError> {
        let response = bridge(&self.client, &self.endpoint, path, body.to_vec())
            .await
            .map_err(|_| ReplyError::ReplyLost)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ReplyError::Rejected(status));
        }
        let bytes = bounded(response, 144 * 1024)
            .await
            .map_err(|_| ReplyError::ReplyLost)?;
        serde_json::from_slice::<Success<T>>(&bytes)
            .map(|result| result.data)
            .map_err(|_| ReplyError::ReplyLost)
    }
}

pub(crate) enum ReplyError {
    Rejected(StatusCode),
    ReplyLost,
}

impl ReplyError {
    pub(crate) fn report(self, operation: &str, session: &SessionKey) -> Failure {
        match self {
            Self::Rejected(status) => format!("ReviewQ {operation} for lead {} returned HTTP {}.", session.as_str(), status.as_u16()).into(),
            Self::ReplyLost => format!("ReviewQ could not confirm {operation} for lead {}. Read the saved state before retrying.", session.as_str()).into(),
        }
    }
}

/// A request the service refused, with the error code it answered, so a caller can say what
/// the code means for its own operation.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ReviewQ returned {}.", self.0)
    }
}

impl std::error::Error for Refused {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ready {
    instance: String,
    browser: String,
    bridge_address: String,
    #[serde(flatten)]
    state: Readiness,
    #[serde(flatten)]
    identity: ServiceIdentity,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Readiness {
    pub(crate) ready: bool,
    pub(crate) recovery_complete: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    lead_session_key: SessionKey,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refresh {
    refresh_id: EventCursor,
    state: RefreshState,
}

#[derive(Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum RefreshState {
    Running,
    Succeeded,
    Failed,
    Superseded,
}

/// Posts `body` to the bridge route `path` with the bridge credential, once a signed status
/// request has proved that the listener is this installation's service instance and that it
/// is ready. The credential is never sent, and no reply is read, without that proof. Fails
/// without posting when the status reply is unsigned, names another instance or reports a
/// service still starting, and fails when either request fails.
pub(crate) async fn bridge(
    client: &Client,
    endpoint: &ServiceEndpoint,
    path: &str,
    body: Vec<u8>,
) -> Result<reqwest::Response, Failure> {
    bridge_as(client, endpoint, path, body, endpoint.bridge_headers()?).await
}

/// `bridge` with `headers` in place of the bare bridge credential, which they include.
pub(crate) async fn bridge_as(
    client: &Client,
    endpoint: &ServiceEndpoint,
    path: &str,
    body: Vec<u8>,
    headers: reqwest::header::HeaderMap,
) -> Result<reqwest::Response, Failure> {
    let control = endpoint.control();
    let status = signed(client, control, "GET", "/api/v1/status", b"").await?;
    verify_ready(control, &status)?;
    let request = client
        .post(format!("http://{}{path}", control.bridge_address()))
        .headers(headers)
        .header("content-type", "application/json")
        .body(body)
        .build()?;
    connect::send(client, control, request).await
}

pub(crate) async fn status(data_dir: &Path) -> Result<(), Failure> {
    let path = runtime_settings::config_path(data_dir, false);
    if !has_descriptor(data_dir)? {
        println!(
            "{}",
            serde_json::json!({"data": {"ready": false, "runtimeConfig": path}})
        );
        return Ok(());
    }
    let endpoint = read_endpoint(data_dir)?;
    let endpoint = endpoint.control();
    let body = signed(&client()?, endpoint, "GET", "/api/v1/status", b"").await?;
    verify_service(endpoint, &body)?;
    let mut status: serde_json::Value = serde_json::from_slice(&body)?;
    status["data"]["runtimeConfig"] = serde_json::to_value(path)?;
    println!("{status}");
    Ok(())
}

pub(crate) async fn refresh(data_dir: &Path) -> Result<(), Failure> {
    let endpoint = read_endpoint(data_dir)?;
    let endpoint = endpoint.control();
    let client = client()?;
    let body = signed(&client, endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(endpoint, &body)?;
    let mut bytes = signed(&client, endpoint, "POST", "/api/v1/queue/refresh", b"").await?;
    let mut receipt = serde_json::from_slice::<Success<Refresh>>(&bytes)?.data;
    let id = receipt.refresh_id;
    let path = format!("/api/v1/queue/refresh/{}", id.get());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    while receipt.state == RefreshState::Running && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(750)).await;
        bytes = signed(&client, endpoint, "GET", &path, b"")
            .await
            .map_err(|error| {
                format!(
                    "{} Read refresh {} to inspect the recorded outcome.",
                    with_full_stop(&error.to_string()),
                    id.get()
                )
            })?;
        receipt = serde_json::from_slice::<Success<Refresh>>(&bytes)?.data;
        if receipt.refresh_id != id {
            return Err("The service returned a different refresh ID.".into());
        }
    }
    println!("{}", String::from_utf8(bytes)?);
    if receipt.state != RefreshState::Succeeded {
        return Err(format!("Refresh {} has no successful publication.", id.get()).into());
    }
    Ok(())
}

pub(crate) async fn open(data_dir: &Path, options: Open) -> Result<(), Failure> {
    let endpoint = read_endpoint(data_dir)?;
    let endpoint = endpoint.control();
    let client = client()?;
    let status = signed(&client, endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(endpoint, &status)?;
    let url = reqwest::Url::parse(&format!("http://{}/", endpoint.browser()))?;
    if options.print_url {
        println!("{url}");
        return Ok(());
    }
    if !browser::open(&url).await {
        println!("Open ReviewQ at {url}");
    }
    Ok(())
}

/// Sends a signed control request to the ready service of the data directory `data_dir` and
/// prints its reply, read up to `limit` bytes.
pub(crate) async fn request(
    data_dir: &Path,
    path: &str,
    body: &[u8],
    limit: usize,
) -> Result<(), Failure> {
    let endpoint = read_endpoint(data_dir)?;
    let endpoint = endpoint.control();
    let client = client()?;
    let status = signed(&client, endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(endpoint, &status)?;
    let response = signed_limit(&client, endpoint, "POST", path, body, limit).await?;
    println!("{}", String::from_utf8(response)?);
    Ok(())
}

pub(crate) async fn signed(
    client: &Client,
    endpoint: &ControlEndpoint,
    method: &str,
    target: &str,
    body: &[u8],
) -> Result<Vec<u8>, Failure> {
    signed_limit(client, endpoint, method, target, body, 8192).await
}

pub(crate) async fn signed_limit(
    client: &Client,
    endpoint: &ControlEndpoint,
    method: &str,
    target: &str,
    body: &[u8],
    limit: usize,
) -> Result<Vec<u8>, Failure> {
    let proof = endpoint.sign(method, target, body)?;
    let mut request = client
        .request(
            method.parse()?,
            format!("http://{}{}", endpoint.bridge_address(), target),
        )
        .headers(proof.headers.clone());
    if !body.is_empty() {
        request = request
            .header("content-type", "application/json")
            .body(body.to_vec());
    }
    let response = connect::send(client, endpoint, request.build()?).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = bounded(response, limit).await?;
    endpoint.verify_response(&proof, status.as_u16(), &headers, &bytes)?;
    if !status.is_success() {
        if let Ok(failure) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(code) = failure
                .pointer("/error/code")
                .and_then(serde_json::Value::as_str)
            && code.len() <= 64
            && code
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        {
            return Err(Refused(code.to_owned()).into());
        }
        return Err("ReviewQ rejected the operation.".into());
    }
    Ok(bytes)
}

pub(crate) fn verify_ready(endpoint: &ControlEndpoint, bytes: &[u8]) -> Result<(), Failure> {
    if !verify_service(endpoint, bytes)?.ready {
        return Err("Service instance is still starting.".into());
    }
    Ok(())
}

pub(crate) fn verify_service(
    endpoint: &ControlEndpoint,
    bytes: &[u8],
) -> Result<Readiness, Failure> {
    let ready = serde_json::from_slice::<Success<Ready>>(bytes)?.data;
    if ready.instance != endpoint.instance()
        || ready.identity != *endpoint.identity()
        || ready.browser != endpoint.browser().to_string()
        || ready.bridge_address != endpoint.bridge_address().to_string()
    {
        return Err("Service response identifies a different instance.".into());
    }
    Ok(ready.state)
}

pub(crate) async fn bounded(
    mut response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > max - bytes.len() {
            return Err("Service response exceeds limit.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn client() -> Result<Client, Failure> {
    client_with_timeout(Some(Duration::from_secs(30)))
}

/// The endpoint of the data directory `data_dir`'s service, once the bridge file proves that
/// service is this installation's.
pub(crate) fn read_bridge_endpoint(data_dir: &Path) -> Result<ServiceEndpoint, Failure> {
    let endpoint = read_endpoint(data_dir)?;
    install::bridge::verify(data_dir, &endpoint)?;
    Ok(endpoint)
}

pub(crate) fn json_file<T: DeserializeOwned>(path: &Path, max: u64) -> Result<T, Failure> {
    let mut content = Vec::new();
    regular_file(path)?
        .take(max + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > max {
        return Err("The metadata file exceeds its size limit.".into());
    }
    Ok(serde_json::from_slice(&content)
        .map_err(|_| "The metadata file does not match the expected JSON fields.")?)
}

pub(crate) fn print(value: &impl Serialize) -> Result<(), Failure> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn client_with_timeout(timeout: Option<Duration>) -> Result<Client, Failure> {
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2));
    let client = match timeout {
        Some(timeout) => client.timeout(timeout),
        None => client,
    };
    Ok(client.build()?)
}

fn regular_file(path: &Path) -> Result<File, Failure> {
    let file = File::from(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err("Expected a regular file.".into());
    }
    Ok(file)
}
