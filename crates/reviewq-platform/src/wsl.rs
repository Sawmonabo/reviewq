//! Windows Subsystem for Linux: whether this Linux runs on it, its distribution, and the
//! Windows PowerShell it reaches.

use std::path::PathBuf;

/// Whether this Linux runs on a WSL kernel.
pub fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .is_ok_and(|release| release.to_ascii_lowercase().contains("wsl"))
}

/// The WSL distribution this runs in, as `WSL_DISTRO_NAME` names it.
pub fn distribution() -> Option<String> {
    std::env::var("WSL_DISTRO_NAME").ok()
}

/// Windows PowerShell, when this is WSL and Windows is reachable at `/mnt/c`.
pub fn windows_powershell() -> Option<PathBuf> {
    let windows = PathBuf::from("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe");
    (windows.is_file() && is_wsl()).then_some(windows)
}
