use std::path::PathBuf;

use reviewq_daemon::endpoint::default_data_dir;

type Failure = Box<dyn std::error::Error + Send + Sync>;

pub(crate) fn profile(override_path: Option<PathBuf>) -> Result<PathBuf, Failure> {
    if let Some(path) = override_path {
        return Ok(path);
    }
    Ok(default_data_dir().ok_or("cannot resolve a private profile")?)
}
