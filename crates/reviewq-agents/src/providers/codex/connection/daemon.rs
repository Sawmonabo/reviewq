//! Finding and reaching the user's Codex daemon: its discovery, the socket and owner checks,
//! the session's handshake and the loop that serves one session after another.
//!
//! What ReviewQ assumes about Codex beyond its documented app-server protocol, each read in
//! Codex's own source:
//! - `codex app-server daemon version` prints the running daemon's status, its socket path and
//!   its version, and starts no daemon.
//! - The socket is in a folder of the Codex home or links to a private short path in a folder
//!   only its owner can read.
//! - A thread ID is a UUID version 7 (`ThreadId::new` calls `Uuid::now_v7` in
//!   `codex-rs/protocol`), whose first 48 bits are the Unix time in milliseconds, so a
//!   thread's ID tells when Codex created it (`hooks::reload`).

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use reviewq_core::Error;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::super::live_transcript::signals::Live;
use super::super::questions::Questions;
use super::frame::send;
use super::queue::{Guarded, Inbox};
use super::reach::{Reach, Sightings};
use super::{
    AnswerError, CallError, DEADLINE, FRAME_LIMIT, Served, Socket, accept_initialize, exchange,
    initialize_params, multiplex,
};

const DISCOVERY_LIMIT: u64 = 16 * 1024;

pub(super) struct Daemon {
    pub(super) executable: PathBuf,
    pub(super) profile: PathBuf,
    pub(super) owner: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Discovery {
    status: String,
    socket_path: PathBuf,
    app_server_version: Option<String>,
}

impl Daemon {
    pub(super) async fn run(
        self,
        mut inbox: Inbox,
        questions: Arc<Mutex<Questions>>,
        live: Arc<Live>,
        reach: Arc<Mutex<Reach>>,
        served: Arc<Mutex<Option<Arc<Served>>>>,
    ) {
        let mut id = 1_u64;
        let mut sightings = Sightings::new();
        loop {
            // A session starts for the first request that needs one. An answer needs a question
            // the open session showed, so one that comes with no session open is unsent.
            let first = tokio::select! {
                request = inbox.plain.recv() => match request {
                    Some(request) => multiplex::First::Plain(request),
                    None => break,
                },
                request = inbox.guarded.recv() => match request {
                    Some(Guarded::Rpc(request, guard)) => {
                        multiplex::First::Guarded(Box::new((request, guard)))
                    }
                    Some(Guarded::Answer(answer)) => {
                        let _ = answer.reply.send(Err(AnswerError::BeforeSend));
                        continue;
                    }
                    None => break,
                },
            };
            if first.reply().is_closed() {
                continue;
            }
            let connected = timeout(DEADLINE, async {
                let (stream, bound) = self.open().await?;
                Ok::<_, Error>((self.handshake(stream).await, bound))
            })
            .await;
            let (reached, connected) = match connected {
                Ok(Ok((socket, bound))) => (
                    Reach::Bound(bound.map(|bound| sightings.age(bound))),
                    socket,
                ),
                Ok(Err(error)) => (Reach::Unknown, Err(error)),
                Err(_) => (Reach::Unknown, Err(Error::Unavailable)),
            };
            if let Ok(mut current) = reach.lock() {
                *current = reached;
            }
            let Ok((mut socket, home)) = connected else {
                let _ = first
                    .into_reply()
                    .send(Err(CallError::BeforeSend(Error::Unavailable)));
                continue;
            };
            let session = Arc::new(Served::new(home.join("hooks.json")));
            if let Ok(mut current) = served.lock() {
                *current = Some(session.clone());
            }
            multiplex::run(
                &mut socket,
                first,
                &mut inbox,
                &questions,
                &live,
                &session,
                &mut id,
            )
            .await;
            live.disconnect();
            session.tools.end();
            if let Ok(mut current) = served.lock() {
                *current = None;
            }

            if let Ok(mut cache) = questions.lock() {
                cache.disconnect();
            }
        }
    }

    /// Connects to the profile's daemon socket and reads when it was bound.
    pub(super) async fn open(&self) -> Result<(UnixStream, Option<SystemTime>), Error> {
        let discovery = self.discover().await?;
        let socket_path = self.verified_socket(&discovery.socket_path).await?;
        let bound = tokio::fs::metadata(&socket_path)
            .await
            .ok()
            .and_then(|socket| socket.modified().ok());
        let stream = UnixStream::connect(socket_path)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok((stream, bound))
    }

    /// Opens the session on `stream` and returns it with the Codex home the daemon names.
    pub(super) async fn handshake(&self, stream: UnixStream) -> Result<(Socket, PathBuf), Error> {
        if stream.peer_cred().map_err(|_| Error::Unavailable)?.uid() != self.owner {
            return Err(Error::Forbidden);
        }

        let config = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT))
            .max_write_buffer_size(256 * 1024);
        let (mut ws, _) = client_async_with_config("ws://localhost/", stream, Some(config))
            .await
            .map_err(|_| Error::Unavailable)?;
        let result = exchange(&mut ws, 1, "initialize", initialize_params())
            .await
            .map_err(|_| Error::Unavailable)??;
        let (home, initialized) = accept_initialize(result, &self.profile)?;
        send(&mut ws, initialized)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok((ws, home))
    }

    async fn verified_socket(&self, locator: &Path) -> Result<PathBuf, Error> {
        let parent = locator.parent().ok_or(Error::Forbidden)?;
        if !parent.starts_with(&self.profile)
            || tokio::fs::canonicalize(parent).await.ok().as_deref() != Some(parent)
        {
            return Err(Error::Forbidden);
        }
        let metadata = tokio::fs::symlink_metadata(locator)
            .await
            .map_err(|_| Error::Unavailable)?;
        if metadata.uid() != self.owner {
            return Err(Error::Forbidden);
        }
        if metadata.file_type().is_socket() {
            return Ok(locator.into());
        }
        if !metadata.is_symlink() {
            return Err(Error::Forbidden);
        }
        // Codex uses a private short socket path when it publishes a Unix locator.
        let target = tokio::fs::canonicalize(locator)
            .await
            .map_err(|_| Error::Unavailable)?;
        let target_parent = target.parent().ok_or(Error::Forbidden)?;
        let directory = tokio::fs::metadata(target_parent)
            .await
            .map_err(|_| Error::Unavailable)?;
        let socket = tokio::fs::symlink_metadata(&target)
            .await
            .map_err(|_| Error::Unavailable)?;
        if directory.uid() != self.owner
            || directory.mode() & 0o777 != 0o700
            || socket.uid() != self.owner
            || !socket.file_type().is_socket()
        {
            return Err(Error::Forbidden);
        }
        Ok(target)
    }

    async fn discover(&self) -> Result<Discovery, Error> {
        let mut child = Command::new(&self.executable)
            .args(["app-server", "daemon", "version"])
            .current_dir(Path::new("/"))
            .env("CODEX_HOME", &self.profile)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::Unavailable)?;
        let stdout = child.stdout.take().ok_or(Error::Unavailable)?;
        let mut bytes = Vec::new();
        stdout
            .take(DISCOVERY_LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Unavailable)?;
        if bytes.len() as u64 > DISCOVERY_LIMIT
            || !child
                .wait()
                .await
                .map_err(|_| Error::Unavailable)?
                .success()
        {
            return Err(Error::Unavailable);
        }
        let discovery: Discovery =
            serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if discovery.status != "running"
            || discovery
                .app_server_version
                .as_deref()
                .is_none_or(str::is_empty)
        {
            return Err(Error::Unavailable);
        }
        Ok(discovery)
    }
}

/// The user whose Codex daemon ReviewQ may talk to for the Codex home `profile`, a real
/// path: its owner, and only for a folder no other user can write to. The one rule for both
/// ways ReviewQ talks to a daemon, the service's connection and a single request.
pub(in crate::providers::codex) fn home_owner(profile: &Path) -> Result<u32, Error> {
    let metadata = std::fs::metadata(profile).map_err(|_| Error::Unavailable)?;
    if !metadata.is_dir() || metadata.mode() & 0o022 != 0 {
        return Err(Error::Forbidden);
    }
    Ok(metadata.uid())
}
