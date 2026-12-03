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

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use reviewq_core::providers::agents::capabilities::Delivery;
    use reviewq_core::providers::agents::provider::AgentProvider;
    use reviewq_core::providers::agents::registry::AgentRegistry;
    use reviewq_core::sessions::identity::HostProvider;

    use super::claude::Claude;
    use super::claude::cli::Cli;
    use super::claude::provider::ClaudeCode;
    use super::codex::Codex;

    /// No agent declares how a message reaches it or whether it resumes a lost session: the
    /// registry reads both from the parts each agent fills. Nothing here runs either program.
    #[tokio::test]
    async fn the_registry_reads_delivery_and_recovery_from_the_parts_each_agent_fills() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("program");
        fs::write(&program, b"").unwrap();
        let [codex_home, claude_home] = ["codex", "claude"].map(|name| {
            let home = folder.path().join(name);
            fs::create_dir(&home).unwrap();
            fs::set_permissions(&home, Permissions::from_mode(0o700)).unwrap();
            home
        });
        let codex: Arc<dyn AgentProvider> =
            Arc::new(Codex::new(program.clone(), codex_home, None).unwrap());
        let claude: Arc<dyn AgentProvider> = Arc::new(ClaudeCode::new(
            Arc::new(Claude::new(claude_home.clone()).unwrap()),
            Some(Arc::new(Cli::new(program, claude_home, false).unwrap())),
        ));
        let registry = AgentRegistry::new(vec![codex, claude]).unwrap();

        let codex = registry.get(HostProvider::Codex).unwrap();
        assert_eq!(codex.delivery, Delivery::Direct);
        assert!(codex.recovers_lost_session);
        let claude = registry.get(HostProvider::Claude).unwrap();
        assert_eq!(claude.delivery, Delivery::Polling);
        assert!(!claude.recovers_lost_session);
    }
}
