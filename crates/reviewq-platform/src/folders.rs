//! The standard folders: the home folder, the XDG data, config and state folders, and the
//! programs on `PATH`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// `HOME` as it is set, with no check.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `XDG_DATA_HOME`, else `~/.local/share` (see `xdg`).
pub fn data_home() -> Option<PathBuf> {
    xdg("XDG_DATA_HOME", ".local/share")
}

/// `XDG_CONFIG_HOME`, else `~/.config` (see `xdg`).
pub fn config_home() -> Option<PathBuf> {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// `XDG_STATE_HOME`, else `~/.local/state` (see `xdg`).
pub fn state_home() -> Option<PathBuf> {
    xdg("XDG_STATE_HOME", ".local/state")
}

/// The program `name`: itself when it is an absolute path, else the first absolute folder on
/// `PATH` that holds it. Either way it must be a file with an execute bit.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let valid = |path: &Path| {
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    if path.is_absolute() {
        return valid(path).then(|| path.to_path_buf());
    }
    let search = std::env::var_os("PATH")?;
    std::env::split_paths(&search)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(path))
        .find(|path| valid(path))
}

/// The folder `variable` names when it is an absolute path, else `fallback` under `HOME` when
/// `HOME` is absolute, else `None`.
fn xdg(variable: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home()
                .filter(|home| home.is_absolute())
                .map(|home| home.join(fallback))
        })
}
