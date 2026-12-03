//! Each agent's install steps as the installer calls them, for every agent in the list's order:
//! the context every phase reads, the release as an agent sees it, and the lines a phase
//! reports, printed where it ran. An install, a rollback and an uninstall each have their own
//! walk here; a rollback never calls an agent's `remove`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::commands::DaemonClient;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::installer::{
    AgentRecord, InstallContext, InstallError, ReleaseEntry, Stream, UnitSetting,
};
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_daemon::runtime_settings::Settings;
use reviewq_platform::folders::find_executable;

use super::journal::Release;
use super::{Failure, folders::Folders, unit};

/// Every agent with the context of its phases, in the list's order.
pub(super) type Agents = Vec<(&'static AgentRegistration, InstallContext)>;

/// Every agent's context. `unit`, the bytes of the installed unit, says whether it named
/// each agent's home; without one the environment says. `settings` name each agent's program.
pub(super) fn contexts(
    paths: &Folders,
    unit: Option<&[u8]>,
    settings: Option<&Settings>,
    bundle_root: Option<PathBuf>,
) -> Agents {
    AGENT_PROVIDERS
        .iter()
        .map(|agent| {
            let configured =
                settings.and_then(|settings| settings.command(agent.descriptor.command_config_key));
            let command = agent_command(paths, agent.descriptor.id, configured);
            let cx = context(paths, agent.descriptor, unit, command, bundle_root.clone());
            (agent, cx)
        })
        .collect()
}

/// The context of the phases of the agent `descriptor` declares, as `contexts` makes it.
pub(crate) fn context(
    paths: &Folders,
    descriptor: &AgentDescriptor,
    unit: Option<&[u8]>,
    agent_command: Option<PathBuf>,
    bundle_root: Option<PathBuf>,
) -> InstallContext {
    let (agent_home, named) = paths.agent_home(descriptor);
    InstallContext {
        data_dir: paths.data_dir.clone(),
        launcher: paths.launcher.clone(),
        state: paths.state.clone(),
        config: paths.config.clone(),
        user_home: paths.home.clone(),
        agent_home,
        agent_home_is_explicit: unit
            .map_or(named, |unit| unit::names(unit, descriptor.home.variable)),
        agent_command,
        bundle_root,
        mcp_url: None,
        daemon: None,
    }
}

/// Each agent's setting in the service unit, in the list's order.
pub(super) fn unit_settings(agents: &Agents) -> Vec<UnitSetting> {
    agents
        .iter()
        .map(|(agent, cx)| agent.installer.unit_setting(cx))
        .collect()
}

/// Every set of settings an earlier unit of `release` may have been rendered with, in the
/// order to try them, the first agent's choice outermost.
pub(super) fn earlier_unit_settings(agents: &Agents, release: &Release) -> Vec<Vec<UnitSetting>> {
    let mut combinations = vec![Vec::new()];
    for (agent, cx) in agents {
        let choices = agent
            .installer
            .earlier_unit_settings(cx, release.agents.get(agent.descriptor.id));
        combinations = combinations
            .into_iter()
            .flat_map(|chosen: Vec<UnitSetting>| {
                choices.iter().map(move |setting| {
                    let mut chosen = chosen.clone();
                    chosen.push(setting.clone());
                    chosen
                })
            })
            .collect();
    }
    combinations
}

/// Each agent's record for the release being installed, for the agents it sets up.
pub(super) async fn plan(agents: &Agents) -> Result<BTreeMap<String, AgentRecord>, Failure> {
    let mut records = BTreeMap::new();
    for (agent, cx) in agents {
        if let Some(record) = agent.installer.plan(cx).await.map_err(failed)? {
            records.insert(agent.descriptor.id.to_owned(), record);
        }
    }
    Ok(records)
}

/// Each agent's check of the release's own files, before anything is staged.
pub(super) async fn check(agents: &Agents, next: &Release) -> Result<(), Failure> {
    for (agent, cx) in agents {
        if let Some(record) = next.agents.get(agent.descriptor.id) {
            agent.installer.check(cx, record).await.map_err(failed)?;
        }
    }
    Ok(())
}

/// Each agent's check that refuses an entry neither release owns: before the first pass
/// changes anything, and again in the second with `retry` set.
pub(super) async fn preflight(
    agents: &Agents,
    old: Option<&Release>,
    next: &Release,
    retry: bool,
) -> Result<(), Failure> {
    for (agent, cx) in agents {
        let old = old.map(|release| entry(release, agent));
        agent
            .installer
            .preflight(cx, old, entry(next, agent), retry)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// Switches each agent from `old` to `next`, before the service is reloaded.
pub(super) async fn activate(
    agents: &Agents,
    old: Option<&Release>,
    next: &Release,
) -> Result<(), Failure> {
    for (agent, cx) in agents {
        let old = old.map(|release| entry(release, agent));
        agent
            .installer
            .activate(cx, old, entry(next, agent))
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// A rollback's step: switches each agent from the release that failed back to `previous`.
/// An agent `previous` set up gets the home its unit, `unit`, named.
pub(super) async fn restore(
    agents: &Agents,
    failed_release: &Release,
    previous: &Release,
    unit: &[u8],
) -> Result<(), Failure> {
    for (agent, cx) in agents {
        let mut cx = cx.clone();
        if previous.agents.contains_key(agent.descriptor.id) {
            cx.agent_home_is_explicit = unit::names(unit, agent.descriptor.home.variable);
        }
        agent
            .installer
            .activate(
                &cx,
                Some(entry(failed_release, agent)),
                entry(previous, agent),
            )
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// Runs each agent's step once the new service answers at `mcp_url` through `daemon`, and
/// prints its lines as it returns. Returns the lines each agent prints last of all.
pub(super) async fn after_start(
    agents: &mut Agents,
    next: &Release,
    mcp_url: &str,
    daemon: &Arc<dyn DaemonClient>,
) -> Vec<(Stream, String)> {
    let mut closing = Vec::new();
    for (agent, cx) in agents {
        cx.mcp_url = Some(mcp_url.to_owned());
        cx.daemon = Some(daemon.clone());
        let report = agent
            .installer
            .after_start(cx, next.agents.get(agent.descriptor.id))
            .await;
        print(&report.lines);
        closing.extend(report.closing);
    }
    closing
}

/// An uninstall's step: takes away each agent's entries for `installed`, `None` when no
/// release is active, and prints each agent's lines as it returns. Returns the entries an
/// agent kept by rule.
pub(super) async fn remove(
    agents: &Agents,
    installed: Option<&Release>,
) -> Result<Vec<PathBuf>, Failure> {
    let mut kept = Vec::new();
    for (agent, cx) in agents {
        let report = agent
            .installer
            .remove(cx, installed.map(|release| entry(release, agent)))
            .await
            .map_err(failed)?;
        print(&report.lines);
        kept.extend(report.kept);
    }
    Ok(kept)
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

/// The agent's program: the configured one, or `~/.local/bin/<agent>`, when it is found.
fn agent_command(paths: &Folders, agent: &str, configured: Option<&str>) -> Option<PathBuf> {
    let default = paths.home.join(".local/bin").join(agent);
    find_executable(configured.or_else(|| default.to_str())?)
}

/// `release` as `agent` sees it.
fn entry<'a>(release: &'a Release, agent: &AgentRegistration) -> ReleaseEntry<'a> {
    ReleaseEntry {
        release: &release.id,
        record: release.agents.get(agent.descriptor.id),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{AGENT_PROVIDERS, Folders, contexts, unit_settings};
    use crate::install::{Failure, unit};

    /// Each agent renders the unit line of the setting its installer gives: its variable set
    /// to its home for a value, unset for none. An uninstall reads back that the home was
    /// named exactly when the unit names the variable, from the unit's bytes rather than from
    /// its own environment.
    #[test]
    fn each_agent_renders_its_unit_line_and_reads_it_back() -> Result<(), Failure> {
        let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/reviewq.service.in");
        let home = PathBuf::from("/home/someone");
        for named in [true, false] {
            let paths = |explicit| Folders {
                agent_homes: AGENT_PROVIDERS
                    .iter()
                    .map(|agent| {
                        let id = agent.descriptor.id;
                        (id, home.join(format!("{id} home")), explicit)
                    })
                    .collect(),
                ..Folders::under(home.clone())
            };
            let agents = contexts(&paths(named), None, None, None);
            let settings = unit_settings(&agents);
            let unit = unit::render(&paths(named), &template, &settings)?;
            let text = String::from_utf8(unit.clone())?;
            for setting in &settings {
                let line = match &setting.value {
                    Some(value) => format!(r#"Environment="{}={}""#, setting.key, value.display()),
                    None => format!("UnsetEnvironment={}", setting.key),
                };
                assert!(text.lines().any(|held| held == line), "{line}\n{text}");
            }
            let read = contexts(&paths(!named), Some(&unit), None, None);
            assert_eq!(read.len(), settings.len());
            for ((agent, cx), setting) in read.iter().zip(&settings) {
                let id = agent.descriptor.id;
                assert_eq!(cx.agent_home_is_explicit, setting.value.is_some(), "{id}");
            }
        }
        Ok(())
    }
}
