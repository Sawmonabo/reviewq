//! The agents ReviewQ works with, each in its own folder, and the one list of them.

use std::path::PathBuf;

use reviewq_core::providers::agents::descriptor::AgentHome;
use reviewq_core::providers::agents::installer::InstallFailure;
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_core::providers::agents::transcript::TranscriptFormat;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_platform::folders::find_executable;

pub mod absent;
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

/// ReviewQ's entry in one of an agent's lists, found by the `key` that names it. An agent
/// lists every marketplace and plugin, its built-in and remote ones too, in shapes that change
/// between its versions; only ReviewQ's own entry has to have the shape read here.
pub(crate) fn own<T: serde::de::DeserializeOwned>(
    listed: Vec<serde_json::Value>,
    key: &str,
    name: &str,
) -> Result<Option<T>, InstallFailure> {
    let mut entries = listed.into_iter().filter(|item| item[key] == name);
    let entry = entries.next();
    if entries.next().is_some() {
        return Err(format!("Preserved ambiguous registrations of {name}.").into());
    }
    Ok(entry.map(serde_json::from_value).transpose()?)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use reviewq_core::providers::agents::capabilities::Delivery;
    use reviewq_core::providers::agents::provider::AgentProvider;
    use reviewq_core::providers::agents::registry::AgentRegistry;
    use reviewq_core::providers::agents::services::AgentStore;
    use reviewq_core::sessions::identity::HostProvider;
    use reviewq_core::{Core, Options};
    use reviewq_utils::fs::AbsolutePath;

    use super::claude::Claude;
    use super::claude::cli::Cli;
    use super::claude::provider::ClaudeCode;
    use super::codex::Codex;
    use super::{claude, codex};

    /// No agent declares how a message reaches it or whether it resumes a lost session: the
    /// registry reads both from the parts each agent fills, present or not. Nothing here runs
    /// either program.
    #[tokio::test]
    async fn the_registry_reads_delivery_and_recovery_from_the_parts_each_agent_fills() {
        let folder = tempfile::tempdir().unwrap();
        fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
        let store = AgentStore::new(
            &Core::open(Options {
                database: AbsolutePath::from_canonical(folder.path().join("reviewq.sqlite3"))
                    .unwrap(),
                cursor_key: [0; 32],
                sends_allowed: false,
                validation: false,
                stopping: tokio::sync::watch::channel(false).1,
            })
            .await
            .unwrap(),
        );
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
        let transcripts = Arc::new(Claude::new(claude_home.clone()).unwrap());
        let claude: Arc<dyn AgentProvider> = Arc::new(ClaudeCode::new(
            transcripts.clone(),
            Some(Arc::new(Cli::new(program, claude_home, false).unwrap())),
            store.clone(),
        ));
        let home_only = ClaudeCode::new(transcripts, None, store);
        let present = AgentRegistry::new(vec![codex, claude]).unwrap();
        let absent = AgentRegistry::new(vec![
            Arc::new(codex::provider::ABSENT),
            Arc::new(claude::provider::ABSENT),
        ])
        .unwrap();

        for registry in [&present, &absent] {
            let codex = registry.get(HostProvider::Codex).unwrap();
            assert_eq!(codex.delivery, Delivery::Direct);
            assert!(codex.recovers_lost_session);
            let claude = registry.get(HostProvider::Claude).unwrap();
            assert_eq!(claude.delivery, Delivery::Polling);
            assert!(!claude.recovers_lost_session);
        }
        let installed = |registry: &AgentRegistry, id| {
            let provider = &registry.get(id).unwrap().provider;
            (provider.present(), provider.has_program())
        };
        assert_eq!(installed(&present, HostProvider::Codex), (true, true));
        assert_eq!(installed(&absent, HostProvider::Codex), (false, false));
        assert_eq!(installed(&present, HostProvider::Claude), (true, true));
        assert_eq!(
            (home_only.present(), home_only.has_program()),
            (true, false)
        );
    }
}
