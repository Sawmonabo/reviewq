//! The agents ReviewQ works with, each in its own folder, and the one list of them.

use std::path::PathBuf;

use reviewq_core::providers::agents::descriptor::AgentHome;
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_core::providers::agents::transcript::TranscriptFormat;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_platform::folders::find_executable;

pub mod claude;
pub mod codex;

/// Every agent, one line each, in the order commands ask them.
pub const AGENT_PROVIDERS: &[AgentRegistration] = &[codex::REGISTRATION, claude::REGISTRATION];

/// The transcript format of an agent.
pub fn transcript_format(provider: HostProvider) -> &'static dyn TranscriptFormat {
    match provider {
        HostProvider::Codex => &codex::transcript::CODEX,
        HostProvider::Claude => &claude::transcript::CLAUDE,
    }
}

/// An agent's home folder: the folder its variable names, else its folder under the user's
/// home. `None` unless the path is absolute.
pub fn chosen_home(home: &AgentHome) -> Option<PathBuf> {
    std::env::var_os(home.variable)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|user| PathBuf::from(user).join(home.folder)))
        .filter(|path| path.is_absolute())
}

/// An agent's program: the configured command when there is one, else `name` in
/// `~/.local/bin` when that is a file. `None` in a validation run.
pub fn default_executable(
    name: &str,
    configured: Option<&str>,
    validation: bool,
) -> Option<PathBuf> {
    if validation {
        return None;
    }
    if let Some(configured) = configured {
        return find_executable(configured);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())?;
    let executable = home.join(".local/bin").join(name);
    executable.is_file().then_some(executable)
}
