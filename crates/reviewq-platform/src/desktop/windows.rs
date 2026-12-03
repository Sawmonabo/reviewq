//! Windows desktop notifications from WSL, through Windows PowerShell and ReviewQ's
//! notification identity `Personal.ReviewQ`.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use data_encoding::HEXLOWER;
use reviewq_utils::hash::sha256;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

use super::DesktopOutcome;
use crate::wsl;

/// The picture Windows shows with ReviewQ's notifications, which each release carries.
pub const ICON: &[u8] = include_bytes!("../../assets/notification.png");

pub struct WindowsDesktop {
    executable: PathBuf,
    owner: String,
}

impl WindowsDesktop {
    pub fn available() -> bool {
        wsl::windows_powershell().is_some()
    }

    /// Whether this is WSL but Windows cannot be reached from it, as without `/mnt/c`.
    pub fn unreachable() -> bool {
        wsl::is_wsl() && wsl::windows_powershell().is_none()
    }

    pub fn new(owner: String) -> Option<Self> {
        if owner.len() != 64 || !owner.bytes().all(|ch| ch.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            executable: wsl::windows_powershell()?,
            owner,
        })
    }

    pub async fn registration(
        &self,
        operation: WindowsRegistration,
        digest: &str,
        previous: Option<&str>,
        icon: Option<&[u8]>,
    ) -> io::Result<()> {
        let operation = match operation {
            WindowsRegistration::Check => "check",
            WindowsRegistration::Install => "install",
            WindowsRegistration::Remove => "remove",
        };
        let status = self
            .run(json!({
                "operation": operation,
                "digest": digest,
                "previous": previous,
                "icon": icon.map(|icon| STANDARD.encode(icon)),
            }))
            .await?;
        match status.code() {
            Some(0) => Ok(()),
            Some(22) => Err(io::Error::other(
                "Preserved a conflicting Personal.ReviewQ identity or icon.",
            )),
            _ => Err(io::Error::other(
                "Windows could not verify the Personal.ReviewQ notification identity.",
            )),
        }
    }

    pub async fn test(&self, browser: SocketAddr) -> DesktopOutcome {
        self.show(
            browser,
            "ReviewQ test notification",
            "ReviewQ can reach your desktop.",
            "test",
        )
        .await
    }

    /// Shows one notification with `title` and `body` that opens the dashboard at `browser`
    /// when clicked. A later notification with the same `key` replaces it.
    pub async fn show(
        &self,
        browser: SocketAddr,
        title: &str,
        body: &str,
        key: &str,
    ) -> DesktopOutcome {
        self.send(&format!("http://{browser}/"), title, body, &tag(key))
            .await
    }

    /// Shows one notification with `title` and `body` that opens `url` when clicked. A later
    /// notification with the same `tag` replaces it.
    pub async fn send(&self, url: &str, title: &str, body: &str, tag: &str) -> DesktopOutcome {
        let response = self
            .run(json!({
                "operation": "show",
                "url": url,
                "title": title,
                "body": body,
                "tag": tag,
            }))
            .await;
        // A helper past its wait gave no answer and may have shown it, so it is counted shown;
        // one that reported a failure is tried again.
        match response {
            Ok(status) if status.success() => DesktopOutcome::Delivered(None),
            Ok(status) if status.code() == Some(20) => {
                DesktopOutcome::NotStarted("windows_notification_unavailable")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                DesktopOutcome::NotStarted("windows_notification_unavailable")
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                DesktopOutcome::Delivered(Some("windows_notification_acknowledgement_unavailable"))
            }
            _ => DesktopOutcome::NotStarted("windows_notification_acknowledgement_unavailable"),
        }
    }

    async fn run(&self, mut body: Value) -> io::Result<ExitStatus> {
        body["owner"] = json!(self.owner);
        let payload = STANDARD.encode(serde_json::to_vec(&body)?);
        let child = start_powershell(&self.executable, include_str!("../../assets/windows.ps1"))?;
        send_to_powershell(child, &payload).await
    }
}

pub enum WindowsRegistration {
    Check,
    Install,
    Remove,
}

/// The notification tag for `key`: the first 8 bytes of its SHA-256 digest, in hex.
pub fn tag(key: &str) -> String {
    HEXLOWER.encode(&sha256(key.as_bytes())[..8])
}

/// Starts Windows PowerShell at `executable` running `script`, with its input piped.
pub(crate) fn start_powershell(executable: &Path, script: &str) -> io::Result<Child> {
    let script: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Command::new(executable)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &STANDARD.encode(script),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

/// Writes `input` to `child` and waits for it to end, for at most 15 seconds.
pub(crate) async fn send_to_powershell(mut child: Child, input: &str) -> io::Result<ExitStatus> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Windows input unavailable."))?;
    tokio::time::timeout(Duration::from_secs(15), async move {
        stdin.write_all(input.as_bytes()).await?;
        drop(stdin);
        child.wait().await
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Windows desktop handoff timed out.",
        )
    })?
}
