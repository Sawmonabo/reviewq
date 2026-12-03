//! The agents ReviewQ works with, each in its own folder, and the one list of them.

use std::borrow::Cow;
use std::path::PathBuf;

use data_encoding::HEXLOWER;
use reviewq_core::providers::agents::descriptor::AgentHome;
use reviewq_core::providers::agents::installer::{InstallFailure, ReleaseContext, ReleaseFile};
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_platform::folders::find_executable;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

mod absent;
mod claude;
mod codex;
#[cfg(test)]
mod settings_tests;

/// Every agent, one line each, in the order commands ask them.
pub const AGENT_PROVIDERS: &[AgentRegistration] = &[codex::REGISTRATION, claude::REGISTRATION];
/// The management skill, which each agent's plugin carries at its own path.
const MANAGE_SKILL: &[u8] = include_bytes!("../assets/skills/reviewq-manage/SKILL.md");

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

/// Every file the agents need in a release, at its path inside the release, plugin versions
/// stamped.
pub fn release_files(release: &ReleaseContext<'_>) -> Vec<ReleaseFile> {
    AGENT_PROVIDERS
        .iter()
        .flat_map(|agent| agent.installer.release_files(release))
        .collect()
}

/// The management skill at `path` in a release.
pub(crate) fn manage_skill(path: &'static str) -> ReleaseFile {
    ReleaseFile {
        path,
        contents: Cow::Borrowed(MANAGE_SKILL),
    }
}

/// The version an agent's plugin is stamped with: the release's version up to its first `+`,
/// then `+reviewq.` and the first 20 hex digits of the SHA-256 of what the agent installs from
/// under `root`, taken before the stamp, so a change to any of those files gives the agent a new
/// version to update to. That digest is over the JSON list of each file's path below `root` and
/// its SHA-256, sorted by path, and a newline.
pub(crate) fn content_version(files: &[ReleaseFile], root: &str, version: &str) -> String {
    let mut listed: Vec<[String; 2]> = files
        .iter()
        .filter_map(|file| {
            let path = file.path.strip_prefix(root)?;
            Some([
                path.to_owned(),
                HEXLOWER.encode(&Sha256::digest(&file.contents)),
            ])
        })
        .collect();
    listed.sort();
    let mut text = Value::from(
        listed
            .into_iter()
            .map(|pair| Value::from(pair.to_vec()))
            .collect::<Vec<_>>(),
    )
    .to_string();
    text.push('\n');
    let digest = HEXLOWER.encode(&Sha256::digest(text.as_bytes()));
    let release = version.split('+').next().unwrap_or(version);
    format!("{release}+reviewq.{}", &digest[..20])
}

/// Rewrites the JSON file at `path` among `files` with `edit`, compact and with a final newline,
/// its keys in the file's own order. A file that is not a JSON object is left as it is, and the
/// agent's release check refuses it.
pub(crate) fn stamp(
    files: &mut [ReleaseFile],
    path: &str,
    edit: impl FnOnce(&mut Map<String, Value>),
) {
    let Some(file) = files.iter_mut().find(|file| file.path == path) else {
        return;
    };
    let Ok(Value::Object(mut object)) = serde_json::from_slice(&file.contents) else {
        return;
    };
    edit(&mut object);
    let mut text = Value::Object(object).to_string();
    text.push('\n');
    file.contents = Cow::Owned(text.into_bytes());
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

/// Every agent as an installation without its program or home has it.
#[cfg(test)]
fn absent_agents()
-> Vec<std::sync::Arc<dyn reviewq_core::providers::agents::provider::AgentProvider>> {
    vec![
        std::sync::Arc::new(codex::provider::ABSENT),
        std::sync::Arc::new(claude::provider::ABSENT),
    ]
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::{Arc, Weak};

    use reviewq_core::providers::Registries;
    use reviewq_core::providers::agents::capabilities::Delivery;
    use reviewq_core::providers::agents::registry::AgentRegistry;
    use reviewq_core::providers::agents::services::{
        AgentRuntime, AgentServices, AgentStore, ToolDispatch,
    };
    use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
    use reviewq_core::providers::git_hosting::services::GitHostingServices;
    use reviewq_core::providers::http::HttpClient;
    use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
    use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
    use reviewq_core::{Core, Error, Options};
    use reviewq_protocol::api::{launch, sessions, settings};
    use reviewq_protocol::ids::ProviderId;
    use reviewq_protocol::tools::managing::StartReview;
    use reviewq_utils::fs::AbsolutePath;

    use super::AGENT_PROVIDERS;
    use crate::Dispatcher;

    /// Each agent is built from what start-up found for it, and is present exactly when its
    /// registration says so before core opens. No agent declares how a message reaches it or
    /// whether it resumes a lost session: the registry reads both from the parts each agent
    /// fills, present or not. Core's registry of built agents does not keep core open. Nothing
    /// here runs either program. A request naming an agent the registry does not hold is
    /// refused.
    #[tokio::test]
    async fn each_agent_builds_from_what_start_up_found_as_its_registration_says() {
        let folder = tempfile::tempdir().unwrap();
        fs::set_permissions(folder.path(), Permissions::from_mode(0o700)).unwrap();
        let core = Core::open(Options {
            database: AbsolutePath::from_canonical(folder.path().join("reviewq.sqlite3")).unwrap(),
            cursor_key: [0; 32],
            sends_allowed: false,
            validation: false,
            stopping: tokio::sync::watch::channel(false).1,
            agents: AGENT_PROVIDERS,
        })
        .await
        .unwrap();
        let program = folder.path().join("program");
        fs::write(&program, b"").unwrap();
        let [codex_home, claude_home] = ["codex", "claude"].map(|name| {
            let home = folder.path().join(name);
            fs::create_dir(&home).unwrap();
            fs::set_permissions(&home, Permissions::from_mode(0o700)).unwrap();
            home
        });
        let found = |command: Option<&Path>, home: Option<&Path>| AgentRuntime {
            command: command.map(Path::to_owned),
            home: home.map(Path::to_owned),
            wsl_distribution: None,
            installed: None,
            shutdown: tokio::sync::watch::channel(false).1,
        };
        let build = |runtimes: [AgentRuntime; 2]| {
            let mut present = Vec::new();
            let mut built = Vec::new();
            for (agent, runtime) in AGENT_PROVIDERS.iter().zip(runtimes) {
                present.push((agent.present)(&runtime));
                let tools: Weak<dyn ToolDispatch> = Weak::<Dispatcher>::new();
                let services = AgentServices {
                    core: core.downgrade(),
                    tools,
                    store: AgentStore::new(&core),
                    runtime,
                };
                built.push((agent.build)(services).unwrap());
            }
            let registry = AgentRegistry::new(built).unwrap();
            for (agent, present) in registry.iter().zip(present) {
                assert_eq!(agent.provider.present(), present);
            }
            registry
        };
        let program = Some(program.as_path());
        let full = build([
            found(program, Some(&codex_home)),
            found(program, Some(&claude_home)),
        ]);
        let home_only = build([
            found(None, Some(&codex_home)),
            found(None, Some(&claude_home)),
        ]);
        let none = build([found(None, None), found(None, None)]);

        // The list holds Codex, then Claude Code.
        let [codex_id, claude_id] =
            [0, 1].map(|at| AGENT_PROVIDERS[at].descriptor.provider_id().unwrap());
        for registry in [&full, &none] {
            let codex = registry.get(&codex_id).unwrap();
            assert_eq!(codex.delivery, Delivery::Direct);
            assert!(codex.recovers_lost_session);
            let claude = registry.get(&claude_id).unwrap();
            assert_eq!(claude.delivery, Delivery::Polling);
            assert!(!claude.recovers_lost_session);
        }
        let installed = |registry: &AgentRegistry, id: &ProviderId| {
            let provider = &registry.get(id).unwrap().provider;
            (provider.present(), provider.has_program())
        };
        assert_eq!(installed(&full, &codex_id), (true, true));
        assert_eq!(installed(&home_only, &codex_id), (false, false));
        assert_eq!(installed(&none, &codex_id), (false, false));
        assert_eq!(installed(&full, &claude_id), (true, true));
        assert_eq!(installed(&home_only, &claude_id), (true, false));
        assert_eq!(installed(&none, &claude_id), (false, false));

        // A request naming an agent is refused as `invalid_request` unless the registry holds
        // it: the value does not decode, or it names no agent, as a Git hosting ID does.
        let long = "a".repeat(33);
        for value in ["codex", "Codex", "gitlab", "nope", "", long.as_str()] {
            let named = serde_json::to_string(value).unwrap();
            let decoded = [
                serde_json::from_str::<launch::StartRequest>(&format!(
                    r#"{{"reviewId":"r-1","provider":{named},"expectedSettingsRevision":"3","sourceSha":"0123456789abcdef0123456789abcdef01234567","submissionId":"s-1","model":null,"effort":null,"invocation":{{"kind":"custom","prompt":"Review it."}},"context":null}}"#
                ))
                .map(|request| request.provider),
                serde_json::from_str::<sessions::RegisterSessionRequest>(&format!(
                    r#"{{"reviewId":"r-1","provider":{named},"agentSessionId":"s-1"}}"#
                ))
                .map(|request| request.provider),
                serde_json::from_str::<launch::RunCatalogRequest>(&format!(
                    r#"{{"reviewId":"r-1","provider":{named}}}"#
                ))
                .map(|request| request.provider),
                serde_json::from_str::<settings::CheckoutSkillsRequest>(&format!(
                    r#"{{"expectedRevision":"1","connection":{{"provider":"gitlab","values":{{"origin":"https://h.example"}}}},"token":{{"action":"keep"}},"projectId":"42","checkout":"/c","agent":{named}}}"#
                ))
                .map(|request| request.agent),
                serde_json::from_str::<StartReview>(&format!(
                    r#"{{"target":"!1","provider":{named},"submissionId":"s-1","expectedSha":null,"invocation":null,"context":null,"model":null,"effort":null}}"#
                ))
                .map(|request| request.provider),
            ];
            for provider in decoded {
                let checked = provider.map(|id| full.get(&id).map(|agent| agent.id.clone()));
                match checked {
                    Ok(Ok(id)) => assert_eq!((value, id), ("codex", codex_id.clone())),
                    Ok(Err(error)) => {
                        assert!(matches!(error, Error::InvalidRequest) && value != "codex");
                    }
                    Err(_) => assert!(["Codex", "", long.as_str()].contains(&value), "{value:?}"),
                }
            }
        }

        let http = Arc::new(HttpClient::new().unwrap());
        let hosting = GitHostingServices {
            http: http.clone(),
            scratch_dir: folder.path().to_owned(),
            validation: false,
            is_key: Arc::new(|_| false),
        };
        let trackers = IssueTrackerServices {
            http,
            validation: false,
        };
        let registries = Registries::new(
            full,
            GitHostingRegistry::new(&[], &hosting).unwrap(),
            IssueTrackerRegistry::new(&[], &trackers).unwrap(),
        );
        core.install_providers(registries.unwrap()).unwrap();
        let weak = core.downgrade();
        drop(core);
        assert!(weak.upgrade().is_err());
    }
}
