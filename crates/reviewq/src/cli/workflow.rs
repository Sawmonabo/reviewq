use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Args;
use reqwest::{Client, StatusCode};
use reviewq_agents::providers::AGENT_PROVIDERS;
use reviewq_core::providers::agents::commands::TerminalClaim;
use reviewq_protocol::ids::{ResourceId, SessionKey};
use reviewq_protocol::reply::Success;
use reviewq_transport::ServiceEndpoint;
use rustix::fs::{Mode, OFlags};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::Failure;
use crate::{native_client, runtime};

#[derive(Args)]
pub(super) struct Profile {
    #[arg(long, global = true, conflicts_with = "profile")]
    runtime_root: Option<PathBuf>,
    #[arg(long, global = true, requires = "runtime_root")]
    port: Option<u16>,
}

pub(super) struct Context {
    client: Client,
    endpoint: ServiceEndpoint,
    pub session: SessionKey,
    pub call: ResourceId,
}

pub(super) enum ReplyError {
    Rejected(StatusCode),
    ReplyLost,
}

impl Context {
    /// Connects to the active service as the registered lead of the agent session this
    /// process runs in, which the first agent that finds its session names.
    pub(super) async fn connect(profile: Option<PathBuf>, scope: Profile) -> Result<Self, Failure> {
        let claim = current_session()?;
        if scope
            .runtime_root
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err("The isolated runtime root must be absolute.".into());
        }
        let profile = runtime::profile(scope.runtime_root.or(profile))?;
        let endpoint = runtime::read_native_endpoint(&profile)?;
        if scope
            .port
            .is_some_and(|port| endpoint.browser().port() != port)
        {
            return Err("The active service does not match the requested isolated port.".into());
        }
        let client = native_client::client()?;
        let body = serde_json::to_vec(&claim.body)?;
        let registered = native_client::bridge(
            &client,
            &endpoint,
            &format!("/api/v1{}", claim.registration_route),
            body,
        )
        .await?;
        if !registered.status().is_success() {
            return Err(claim.unregistered.into());
        }
        let body = native_client::bounded(registered, 8192).await?;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Registration {
            lead_session_key: SessionKey,
        }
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

    pub(super) async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &[u8],
    ) -> Result<T, ReplyError> {
        let response = native_client::bridge(&self.client, &self.endpoint, path, body.to_vec())
            .await
            .map_err(|_| ReplyError::ReplyLost)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ReplyError::Rejected(status));
        }
        let bytes = native_client::bounded(response, 144 * 1024)
            .await
            .map_err(|_| ReplyError::ReplyLost)?;
        serde_json::from_slice::<Success<T>>(&bytes)
            .map(|result| result.data)
            .map_err(|_| ReplyError::ReplyLost)
    }
}

impl ReplyError {
    pub(super) fn report(self, operation: &str, session: &SessionKey) -> Failure {
        match self {
            Self::Rejected(status) => format!("ReviewQ {operation} for lead {} returned HTTP {}.", session.as_str(), status.as_u16()).into(),
            Self::ReplyLost => format!("ReviewQ could not confirm {operation} for lead {}. Read the saved state before retrying.", session.as_str()).into(),
        }
    }
}

/// The session the first agent in list order finds this process running in. When none does,
/// the sentence of the first agent that looked.
fn current_session() -> Result<TerminalClaim, &'static str> {
    let mut refusal = None;
    for read in AGENT_PROVIDERS
        .iter()
        .filter_map(|agent| agent.current_session)
    {
        match read() {
            Ok(claim) => return Ok(claim),
            Err(sentence) => {
                refusal.get_or_insert(sentence);
            }
        }
    }
    Err(refusal.unwrap_or("Run this command from an agent's conversation."))
}

pub(super) fn regular_file(path: &Path) -> Result<File, Failure> {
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

pub(super) fn json_file<T: DeserializeOwned>(path: &Path, max: u64) -> Result<T, Failure> {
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

pub(super) fn print(value: &impl Serialize) -> Result<(), Failure> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}
