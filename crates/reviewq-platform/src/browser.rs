//! Opening the dashboard in the user's browser: through Windows under WSL, else `xdg-open`.

use tokio::process::Command;
use url::Url;

use crate::desktop::windows::{send_to_powershell, start_powershell};
use crate::{process::run_command, wsl};

const OPEN_BROWSER_SCRIPT: &str = r"
$ErrorActionPreference = 'Stop'
$start = [Diagnostics.ProcessStartInfo]::new([Console]::In.ReadToEnd())
$start.UseShellExecute = $true
[void][Diagnostics.Process]::Start($start)
";

/// Opens `url` and answers whether it was opened. Under WSL a loopback `http` URL opens through
/// Windows; when Windows PowerShell is missing or would not start, `xdg-open` opens it.
pub async fn open(url: &Url) -> bool {
    match open_windows_browser(url).await {
        Some(opened) => opened,
        None => {
            let mut command = Command::new("xdg-open");
            command.arg(url.as_str());
            run_command(command, false)
                .await
                .is_ok_and(|output| output.success)
        }
    }
}

/// Opens the verified dashboard URL through Windows. `None` means PowerShell could not start.
async fn open_windows_browser(url: &Url) -> Option<bool> {
    let executable = wsl::windows_powershell()?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Some(false);
    }
    let child = start_powershell(&executable, OPEN_BROWSER_SCRIPT).ok()?;
    Some(
        send_to_powershell(child, url.as_str())
            .await
            .is_ok_and(|status| status.success()),
    )
}
