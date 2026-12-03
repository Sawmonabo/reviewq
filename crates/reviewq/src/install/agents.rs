//! Each agent's install steps as the installer calls them: the context every phase reads, the
//! release as an agent sees it, and the lines a phase reports, printed where it ran.

use std::path::PathBuf;

use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::installer::{
    InstallContext, InstallError, ReleaseEntry, Stream, UnitSetting,
};
use reviewq_core::providers::agents::registry::AgentRegistration;

use super::{Failure, Release, native_command, paths::Paths};
use crate::service;
use reviewq_daemon::runtime_settings::Settings;

/// Every agent with the context of its phases, in the list's order.
pub(super) type Agents = Vec<(&'static AgentRegistration, InstallContext)>;

/// Every agent's context. `unit`, the bytes of the installed unit, says whether it named
/// each agent's home; without one the environment says. `settings` name each agent's program.
pub(super) fn contexts(
    paths: &Paths,
    unit: Option<&[u8]>,
    settings: Option<&Settings>,
    bundle_root: Option<PathBuf>,
) -> Agents {
    AGENT_PROVIDERS
        .iter()
        .map(|agent| {
            let configured =
                settings.and_then(|settings| settings.command(agent.descriptor.command_config_key));
            let command = native_command(paths, agent.descriptor.id, configured);
            let cx = context(paths, agent.descriptor, unit, command, bundle_root.clone());
            (agent, cx)
        })
        .collect()
}

/// The context of the phases of the agent `descriptor` declares, as `contexts` makes it.
pub(crate) fn context(
    paths: &Paths,
    descriptor: &AgentDescriptor,
    unit: Option<&[u8]>,
    agent_command: Option<PathBuf>,
    bundle_root: Option<PathBuf>,
) -> InstallContext {
    let (agent_home, named) = paths.agent_home(descriptor);
    InstallContext {
        data_dir: paths.profile.clone(),
        launcher: paths.launcher.clone(),
        state: paths.state.clone(),
        config: paths.config.clone(),
        user_home: paths.home.clone(),
        agent_home,
        agent_home_is_explicit: unit.map_or(named, |unit| {
            service::unit_names(unit, descriptor.home.variable)
        }),
        agent_command,
        bundle_root,
        mcp_url: None,
        daemon: None,
    }
}

/// Each agent's setting in the service unit, by its ID.
pub(super) fn unit_settings(agents: &Agents) -> Vec<(&'static str, UnitSetting)> {
    agents
        .iter()
        .map(|(agent, cx)| (agent.descriptor.id, agent.installer.unit_setting(cx)))
        .collect()
}

/// `release` as `agent` sees it.
pub(super) fn entry<'a>(release: &'a Release, agent: &AgentRegistration) -> ReleaseEntry<'a> {
    ReleaseEntry {
        release: &release.id,
        record: release.agents.get(agent.descriptor.id),
    }
}

/// Prints a phase's lines, each on its stream, in order.
pub(super) fn print(lines: &[(Stream, String)]) {
    for (stream, line) in lines {
        match stream {
            Stream::Out => println!("{line}"),
            Stream::Err => eprintln!("{line}"),
        }
    }
}

/// A phase's failure, once the lines it printed before failing are printed.
pub(super) fn failed(error: InstallError) -> Failure {
    print(&error.printed);
    error.error
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Paths, contexts, unit_settings};
    use crate::install::Failure;
    use crate::service;

    /// Each agent renders its own line of the unit as the unit had it before: Codex's home
    /// always, Claude Code's only when its variable named it and unset otherwise. An uninstall
    /// reads that choice back from the unit's bytes rather than from its own environment.
    #[test]
    fn each_agent_renders_its_unit_line_and_reads_it_back() -> Result<(), Failure> {
        let template =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/reviewq.service.in");
        let home = PathBuf::from("/home/someone");
        for named in [true, false] {
            let paths = |explicit| Paths {
                home: home.clone(),
                profile: home.join(".local/share/reviewq"),
                config_home: home.join(".config"),
                state_home: home.join(".local/state"),
                config: home.join(".config/reviewq"),
                state: home.join(".local/state/reviewq"),
                launcher: home.join(".local/bin/reviewq"),
                unit: home.join(".config/systemd/user/reviewq.service"),
                start_socket: home.join(".config/systemd/user/reviewq-start.socket"),
                start_door: home.join(".config/systemd/user/reviewq-start@.service"),
                agent_homes: vec![
                    ("codex", home.join("codex home"), false),
                    ("claude", home.join("claude"), explicit),
                ],
            };
            let agents = contexts(&paths(named), None, None, None);
            let unit = service::unit(&paths(named), &template, &unit_settings(&agents))?;
            let text = String::from_utf8(unit.clone())?;
            let claude = if named {
                r#"Environment="CLAUDE_CONFIG_DIR=/home/someone/claude""#
            } else {
                "UnsetEnvironment=CLAUDE_CONFIG_DIR"
            };
            for line in [
                r#"Environment="CODEX_HOME=/home/someone/codex home""#,
                claude,
            ] {
                assert!(text.lines().any(|held| held == line), "{line}\n{text}");
            }
            let read = contexts(&paths(!named), Some(&unit), None, None);
            let (_, claude) = read
                .iter()
                .find(|(agent, _)| agent.descriptor.id == "claude")
                .ok_or("Claude Code is not listed.")?;
            assert_eq!(claude.agent_home_is_explicit, named);
        }
        Ok(())
    }
}
