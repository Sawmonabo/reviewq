//! What Claude Code's commands read from the machine.

use std::path::PathBuf;

use crate::providers::chosen_home;
use crate::providers::claude::descriptor::DESCRIPTOR;

/// Claude Code's home folder: `CLAUDE_CONFIG_DIR`, else `.claude` under the user's home.
pub fn home() -> Result<PathBuf, &'static str> {
    chosen_home(&DESCRIPTOR.home).ok_or("cannot resolve the Claude configuration directory")
}
