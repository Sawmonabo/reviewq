//! Desktop notifications through the Linux notification client `notify-send`. The Windows
//! sender is in `windows`.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use url::Url;

pub mod windows;

/// What became of one desktop notification: delivered, with the reason kept when its helper
/// gave no answer within its wait, so it is counted shown and never shown again; or not shown,
/// with the reason stored, which is tried again.
pub enum DesktopOutcome {
    Delivered(Option<&'static str>),
    NotStarted(&'static str),
}

/// The arguments of one `notify-send` call: the application name, the urgency when given,
/// then the title and the body.
pub fn notify_send_arguments(
    urgency: Option<&'static str>,
    title: &str,
    body: &str,
) -> Vec<String> {
    let mut arguments = vec!["--app-name=ReviewQ".to_owned()];
    if let Some(urgency) = urgency {
        arguments.push(format!("--urgency={urgency}"));
    }
    arguments.extend(["--".to_owned(), title.to_owned(), body.to_owned()]);
    arguments
}

/// Shows `body` with a link to `link` through the client at `executable`, and waits up to five
/// seconds for it to say the desktop took it. A client that says no is tried again; one that
/// says nothing in time may have shown it, so it is counted shown.
pub async fn notify_send(executable: &Path, body: &str, link: &Url) -> DesktopOutcome {
    let body = format!(
        "{}\n<a href=\"{}\">Open ReviewQ</a>",
        escape_markup(body),
        escape_markup(link.as_str())
    );
    let spawned = Command::new(executable)
        .args(notify_send_arguments(Some("normal"), "ReviewQ", &body))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DesktopOutcome::NotStarted("desktop_client_unavailable");
        }
        Err(_) => return DesktopOutcome::NotStarted("desktop_client_failed_to_start"),
    };
    match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) if status.success() => DesktopOutcome::Delivered(None),
        Ok(_) => DesktopOutcome::NotStarted("desktop_acknowledgement_unavailable"),
        Err(_) => DesktopOutcome::Delivered(Some("desktop_acknowledgement_unavailable")),
    }
}

/// `text` with the five characters notification markup reads escaped.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
