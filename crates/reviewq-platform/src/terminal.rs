//! Opening a command in a new Windows Terminal tab from WSL.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// Opens a Windows Terminal tab titled ReviewQ that runs `argv` in `directory` of the WSL
/// `distribution`, and answers whether it opened within three seconds. A value that Windows
/// Terminal would split or that holds a control character is refused.
pub async fn open_in_windows_terminal(distribution: &str, directory: &str, argv: &[&str]) -> bool {
    if distribution.starts_with('-')
        || distribution.is_empty()
        || [distribution, directory]
            .into_iter()
            .chain(argv.iter().copied())
            .any(|value| value.contains(';') || value.chars().any(char::is_control))
    {
        return false;
    }
    let mut command = Command::new("wt.exe");
    command
        .args([
            "new-tab",
            "--title",
            "ReviewQ",
            "wsl.exe",
            "--distribution",
            distribution,
            "--cd",
            directory,
            "--exec",
        ])
        .args(argv)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    tokio::time::timeout(Duration::from_secs(3), command.status())
        .await
        .is_ok_and(|status| status.is_ok_and(|status| status.success()))
}
