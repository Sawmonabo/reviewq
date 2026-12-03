use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reqwest::Client;
use reviewq_agents::commands::read_input;
use reviewq_agents::link::{Linked, link_result, link_text};
use reviewq_agents::providers::claude::commands::home as claude_home;
use reviewq_agents::providers::claude::descriptor::DESCRIPTOR as CLAUDE;
use reviewq_core::providers::agents::commands::{DaemonClient, DaemonReply, DaemonRequest};
use reviewq_platform::browser;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_transport::{ServiceEndpoint, ServiceIdentity};
use serde::Deserialize;

use crate::cli::Open;
use crate::runtime;

mod claude;
mod connect;
mod hook;
pub(crate) use claude::{ClaudeBridgeOperation, claude_bridge, claude_hook};

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct Ready {
    instance: String,
    browser: String,
    native: String,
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

/// `path` under the Claude profile's real folder. Claude Code names its files under the
/// profile as it is configured, which may be a symlink, and the service knows the profile by
/// its real path.
pub(crate) fn in_claude_home(path: PathBuf) -> Result<PathBuf, Failure> {
    let home = claude_home()?;
    Ok(match path.strip_prefix(&home) {
        Ok(rest) => home.canonicalize()?.join(rest),
        Err(_) => path,
    })
}

pub(crate) async fn claude(
    profile: &Path,
    session_id: String,
    target: Option<String>,
    proof_stdin: bool,
    transcript: Option<PathBuf>,
) -> Result<(), Failure> {
    let native: AgentSessionId = session_id.parse()?;
    let proof = if proof_stdin {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Proof {
            proof: String,
        }
        Some(serde_json::from_slice::<Proof>(&read_input(1024)?)?.proof)
    } else {
        None
    };
    let endpoint = runtime::read_native_endpoint(profile)?;
    let client = client()?;
    let cwd = std::env::current_dir()?.canonicalize()?;
    let home = claude_home()?.canonicalize()?;
    let transcript = transcript.map(in_claude_home).transpose()?;
    let body = serde_json::to_vec(&serde_json::json!({
        "protocolVersion": 1,
        "sessionId": native.as_str(),
        "cwd": cwd,
        "profile": home,
        "transcript": transcript,
        "target": target,
    }))?;
    let (linked, pending_launch, message, rule) = if target.is_some() {
        // A link of a session whose companion is live must carry that companion's proof.
        let headers = match &proof {
            Some(proof) => endpoint.companion_headers(proof)?,
            None => endpoint.bridge_headers()?,
        };
        let linked = read_link(
            bridge_as(
                &client,
                &endpoint,
                "/api/v1/native/claude/link",
                body,
                headers,
            )
            .await?,
        )
        .await?;
        (
            true,
            false,
            link_text(&endpoint.browser().to_string(), &linked, CLAUDE.name)?,
            linked.rule,
        )
    } else {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Registration {
            registration: Option<Linked>,
            pending_launch: bool,
        }
        let response = bridge(
            &client,
            &endpoint,
            "/api/v1/native/claude/registration",
            body,
        )
        .await?;
        let status = response.status();
        let bytes = bounded(response, 16 * 1024).await?;
        if !status.is_success() {
            return Err("ReviewQ could not verify this Claude Code session.".into());
        }
        let data = serde_json::from_slice::<Envelope<Registration>>(&bytes)?.data;
        if let Some(linked) = data.registration {
            (
                true,
                false,
                format!("ReviewQ · linked to {}", linked.review_id.as_str()),
                None,
            )
        } else if data.pending_launch {
            (
                false,
                true,
                "ReviewQ is confirming this managed Claude launch.".to_owned(),
                None,
            )
        } else {
            (
                false,
                false,
                "ReviewQ · use /reviewq <merge request or ticket> to link this session.".to_owned(),
                None,
            )
        }
    };
    println!(
        "{}",
        serde_json::json!({
            "linked": linked, "pendingLaunch": pending_launch, "message": message, "rule": rule,
        })
    );
    Ok(())
}

/// Posts `body` to the native route `path` with the bridge credential, once a signed status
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
    let status = signed(client, endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(endpoint, &status)?;
    let request = client
        .post(format!("http://{}{path}", endpoint.native()))
        .headers(headers)
        .header("content-type", "application/json")
        .body(body)
        .build()?;
    connect::send(client, endpoint, request).await
}

/// The link a link route answered with `response`, or the sentence for its refusal.
async fn read_link(response: reqwest::Response) -> Result<Linked, Failure> {
    let status = response.status();
    let bytes = bounded(response, 16 * 1024).await?;
    link_result(status.as_u16(), &bytes)
}

pub(crate) async fn status(profile: &Path) -> Result<(), Failure> {
    let path = crate::runtime_settings::config_path(profile, false);
    if !runtime::has_descriptor(profile)? {
        println!(
            "{}",
            serde_json::json!({"data": {"ready": false, "runtimeConfig": path}})
        );
        return Ok(());
    }
    let endpoint = runtime::read_endpoint(profile)?;
    let body = signed(&client()?, &endpoint, "GET", "/api/v1/status", b"").await?;
    verify_service(&endpoint, &body)?;
    let mut status: serde_json::Value = serde_json::from_slice(&body)?;
    status["data"]["runtimeConfig"] = serde_json::to_value(path)?;
    println!("{status}");
    Ok(())
}

pub(crate) async fn refresh(profile: &Path) -> Result<(), Failure> {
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

    let endpoint = runtime::read_endpoint(profile)?;
    let client = client()?;
    let body = signed(&client, &endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(&endpoint, &body)?;
    let mut bytes = signed(&client, &endpoint, "POST", "/api/v1/queue/refresh", b"").await?;
    let mut receipt = serde_json::from_slice::<Envelope<Refresh>>(&bytes)?.data;
    let id = receipt.refresh_id;
    let path = format!("/api/v1/queue/refresh/{}", id.get());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    while receipt.state == RefreshState::Running && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(750)).await;
        bytes = signed(&client, &endpoint, "GET", &path, b"")
            .await
            .map_err(|error| {
                format!(
                    "{error}. Read refresh {} to inspect the recorded outcome.",
                    id.get()
                )
            })?;
        receipt = serde_json::from_slice::<Envelope<Refresh>>(&bytes)?.data;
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

pub(crate) async fn open(profile: &Path, options: Open) -> Result<(), Failure> {
    let endpoint = runtime::read_endpoint(profile)?;
    let client = client()?;
    let status = signed(&client, &endpoint, "GET", "/api/v1/status", b"").await?;
    verify_ready(&endpoint, &status)?;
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

/// The running service behind an endpoint, as an agent's install steps reach it.
pub(crate) struct Daemon(pub(crate) ServiceEndpoint);

impl DaemonClient for Daemon {
    fn post(&self, request: DaemonRequest) -> BoxFuture<'_, Result<DaemonReply, Failure>> {
        Box::pin(async move {
            let client = match request.per_try {
                Some(per_try) => client_with_timeout(Some(per_try))?,
                None => client()?,
            };
            let headers = match &request.proof {
                Some(proof) => self.0.companion_headers(proof)?,
                None => self.0.bridge_headers()?,
            };
            let path = format!("/api/v1{}", request.path);
            let response = bridge_as(&client, &self.0, &path, request.body, headers).await?;
            let status = response.status().as_u16();
            let body = bounded(response, request.reply_limit).await?;
            Ok(DaemonReply { status, body })
        })
    }

    fn control_get(&self, path: &'static str) -> BoxFuture<'_, Result<Vec<u8>, Failure>> {
        Box::pin(
            async move { signed(&client()?, &self.0, "GET", &format!("/api/v1{path}"), b"").await },
        )
    }

    fn browser_address(&self) -> Result<String, Failure> {
        Ok(self.0.browser().to_string())
    }
}

/// The service of the data directory `0`, as an agent's commands reach it: each call finds
/// the service again, so a command reads its own input and environment before it looks.
pub(crate) struct DataDir(pub(crate) PathBuf);

impl DataDir {
    fn daemon(&self) -> Result<Daemon, Failure> {
        Ok(Daemon(runtime::read_native_endpoint(&self.0)?))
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

pub(crate) async fn signed(
    client: &Client,
    endpoint: &ServiceEndpoint,
    method: &str,
    target: &str,
    body: &[u8],
) -> Result<Vec<u8>, Failure> {
    signed_limit(client, endpoint, method, target, body, 8192).await
}

pub(crate) async fn signed_limit(
    client: &Client,
    endpoint: &ServiceEndpoint,
    method: &str,
    target: &str,
    body: &[u8],
    limit: usize,
) -> Result<Vec<u8>, Failure> {
    let proof = endpoint.sign(method, target, body)?;
    let mut request = client
        .request(
            method.parse()?,
            format!("http://{}{}", endpoint.native(), target),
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
        return Err("ReviewQ rejected the operation".into());
    }
    Ok(bytes)
}

/// A request the service refused, with the error code it answered, so a caller can say what
/// the code means for its own operation.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ReviewQ returned {}", self.0)
    }
}

impl std::error::Error for Refused {}

pub(crate) fn verify_ready(endpoint: &ServiceEndpoint, bytes: &[u8]) -> Result<(), Failure> {
    if !verify_service(endpoint, bytes)?.ready {
        return Err("service instance is still starting".into());
    }
    Ok(())
}

pub(crate) fn verify_service(
    endpoint: &ServiceEndpoint,
    bytes: &[u8],
) -> Result<Readiness, Failure> {
    let ready = serde_json::from_slice::<Envelope<Ready>>(bytes)?.data;
    if ready.instance != endpoint.instance()
        || ready.identity != *endpoint.identity()
        || ready.browser != endpoint.browser().to_string()
        || ready.native != endpoint.native().to_string()
    {
        return Err("service response identifies a different instance".into());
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
            return Err("service response exceeds limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn client() -> Result<Client, Failure> {
    client_with_timeout(Some(Duration::from_secs(30)))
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
