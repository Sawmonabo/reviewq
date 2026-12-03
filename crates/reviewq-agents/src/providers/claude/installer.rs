//! Claude Code's install steps: ReviewQ's marketplace and plugin, registered with Claude
//! Code's own plugin commands from the active release's folder.

use std::borrow::Cow;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::installer::files::{REGULAR, conflict, refused_file};
use reviewq_core::providers::agents::installer::{
    AgentInstaller, AgentRecord, InstallContext, InstallError, InstallFailure, InstallReport,
    ReleaseContext, ReleaseEntry, ReleaseFile, Stream, UnitSetting,
};
use reviewq_platform::process::run_command;
use reviewq_utils::fs::open_regular;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::process::Command;

use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::tool_modules;
use crate::providers::{content_version, manage_skill, own, stamp};

/// A file of the plugin's source folder, `plugin/` beside this file, at its path under
/// `hosts/claude/` in a release.
macro_rules! plugin_file {
    ($path:literal) => {
        ReleaseFile {
            path: concat!("hosts/claude/", $path),
            contents: Cow::Borrowed(include_bytes!(concat!("plugin/", $path))),
        }
    };
}

const NAME: &str = "reviewq@reviewq";
/// Where a release keeps the marketplace, the plugin's manifest and the marketplace's list.
const ROOT: &str = "hosts/claude/";
const PLUGIN: &str = "hosts/claude/plugin/.claude-plugin/plugin.json";
const MARKETPLACE: &str = "hosts/claude/.claude-plugin/marketplace.json";
/// What selects the `claude` program that checks a release's plugin, or `skip`.
const RELEASE_CLAUDE: &str = "REVIEWQ_PACKAGE_CLAUDE";
/// The refusal of a release whose plugin or marketplace is not ReviewQ's.
const IDENTITY: &str = "Invalid ReviewQ Claude plugin or marketplace identity.";

pub(crate) static INSTALLER: ClaudeInstaller = ClaudeInstaller;

pub(crate) struct ClaudeInstaller;

impl AgentInstaller for ClaudeInstaller {
    fn plan<'a>(
        &'a self,
        cx: &'a InstallContext,
    ) -> BoxFuture<'a, Result<Option<AgentRecord>, InstallError>> {
        Box::pin(async move {
            let Some(executable) = cx.agent_command.clone() else {
                return Ok(None);
            };
            let registration = plan(cx, executable)?;
            Ok(Some(AgentRecord(serde_json::to_value(registration)?)))
        })
    }

    fn check<'a>(
        &'a self,
        cx: &'a InstallContext,
        next: &'a AgentRecord,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async move { Ok(validate(cx, &decode(next)?).await?) })
    }

    fn preflight<'a>(
        &'a self,
        cx: &'a InstallContext,
        old: Option<ReleaseEntry<'a>>,
        next: ReleaseEntry<'a>,
        retry: bool,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async move { Ok(preflight(cx, old, next, retry).await?) })
    }

    fn activate<'a>(
        &'a self,
        cx: &'a InstallContext,
        old: Option<ReleaseEntry<'a>>,
        next: ReleaseEntry<'a>,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async move {
            // Only a rollback to a release that did not set Claude Code up gets here with an
            // `old` that did: preflight refuses an update that drops it.
            if next.record.is_none() {
                if let Some(failed) = old {
                    remove(cx, failed).await?;
                }
                return Ok(());
            }
            Ok(activate(cx, old, next).await?)
        })
    }

    fn after_start<'a>(
        &'a self,
        _cx: &'a InstallContext,
        next: Option<&'a AgentRecord>,
    ) -> BoxFuture<'a, InstallReport> {
        let line = match next {
            None => DESCRIPTOR.texts.install_unavailable,
            Some(_) => "Use /reload-plugins in open Claude Code sessions to load this release.",
        };
        Box::pin(async move {
            InstallReport {
                closing: vec![(Stream::Out, line.to_owned())],
                ..InstallReport::default()
            }
        })
    }

    fn remove<'a>(
        &'a self,
        cx: &'a InstallContext,
        installed: Option<ReleaseEntry<'a>>,
    ) -> BoxFuture<'a, Result<InstallReport, InstallError>> {
        Box::pin(async move {
            if let Some(installed) = installed {
                remove(cx, installed).await?;
            }
            Ok(InstallReport::default())
        })
    }

    /// `CLAUDE_CONFIG_DIR` only when the home was named: Claude Code keeps a default
    /// project's MCP settings directly under the user's home.
    fn unit_setting(&self, cx: &InstallContext) -> UnitSetting {
        UnitSetting {
            key: DESCRIPTOR.home.variable,
            value: cx.agent_home_is_explicit.then(|| cx.agent_home.clone()),
        }
    }

    /// The release's recorded home, then none: earlier releases rendered the default Claude
    /// Code home as an override.
    fn earlier_unit_settings(
        &self,
        cx: &InstallContext,
        record: Option<&AgentRecord>,
    ) -> Vec<UnitSetting> {
        let home = record
            .and_then(|record| decode(record).ok())
            .map_or_else(|| cx.agent_home.clone(), |host| host.home);
        [Some(home), None]
            .into_iter()
            .map(|value| UnitSetting {
                key: DESCRIPTOR.home.variable,
                value,
            })
            .collect()
    }

    /// The marketplace and the plugin are ReviewQ's, then pass Claude Code's own strict check
    /// when its program is there.
    fn release_check<'a>(&'a self, staged: &'a Path) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async move {
            check_identity(staged)?;
            Ok(check_release(&staged.join("hosts/claude")).await?)
        })
    }

    /// The marketplace and the plugin, with the plugin's tool modules and the management
    /// skill, the plugin's version and the marketplace's stamped with what they hold.
    fn release_files(&self, release: &ReleaseContext<'_>) -> Vec<ReleaseFile> {
        let mut files = vec![
            plugin_file!(".claude-plugin/marketplace.json"),
            plugin_file!("plugin/.claude-plugin/plugin.json"),
            plugin_file!("plugin/hooks/hooks.json"),
            plugin_file!("plugin/hooks/bridge.js"),
            plugin_file!("plugin/hooks/children.js"),
            plugin_file!("plugin/hooks/presence.js"),
            plugin_file!("plugin/hooks/delivery.js"),
            plugin_file!("plugin/hooks/questions.js"),
            plugin_file!("plugin/hooks/register.jsx"),
            plugin_file!("plugin/hooks/settings.js"),
            plugin_file!("plugin/hooks/tools.js"),
            plugin_file!("plugin/hooks/workflow.js"),
            plugin_file!("plugin/state.d.ts"),
        ];
        files.extend(tool_modules::files(release.tools));
        files.push(manage_skill(
            "hosts/claude/plugin/skills/reviewq-manage/SKILL.md",
        ));
        let version = Value::from(content_version(&files, ROOT, release.version));
        stamp(&mut files, PLUGIN, |plugin| {
            plugin.insert("version".into(), version.clone());
        });
        stamp(&mut files, MARKETPLACE, |market| {
            if let Value::Object(metadata) = market
                .entry("metadata")
                .or_insert_with(|| Value::Object(Default::default()))
            {
                metadata.insert("version".into(), version.clone());
            }
            if let Some(Value::Array(plugins)) = market.get_mut("plugins")
                && let Some(Value::Object(entry)) =
                    plugins.iter_mut().find(|entry| entry["name"] == "reviewq")
            {
                entry.insert("version".into(), version);
            }
        });
        files
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    executable: PathBuf,
    home: PathBuf,
    version: String,
}

impl Registration {
    async fn call(
        &self,
        cx: &InstallContext,
        args: &[&str],
        allow_failure: bool,
    ) -> Result<(bool, String), InstallFailure> {
        let mut command = Command::new(&self.executable);
        command.args(args).current_dir(&cx.state);
        if cx.agent_home_is_explicit || self.home != cx.user_home.join(DESCRIPTOR.home.folder) {
            command.env(DESCRIPTOR.home.variable, &self.home);
        } else {
            command.env_remove(DESCRIPTOR.home.variable);
        }
        // Claude's error output carries its reason for a failed command.
        Ok(run_command(command, true).await?.checked(allow_failure)?)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        cx: &InstallContext,
        args: &[&str],
    ) -> Result<T, InstallFailure> {
        let (_, output) = self.call(cx, args, false).await?;
        Ok(serde_json::from_str(&output)?)
    }

    async fn observe(&self, cx: &InstallContext) -> Result<Observed, InstallFailure> {
        let markets = self
            .json(cx, &["plugin", "marketplace", "list", "--json"])
            .await?;
        let plugins = self.json(cx, &["plugin", "list", "--json"]).await?;
        Ok(Observed {
            market: own(markets, "name", "reviewq")?,
            plugin: own(plugins, "id", NAME)?,
        })
    }

    async fn uninstall(&self, cx: &InstallContext) -> Result<(), InstallFailure> {
        self.call(
            cx,
            &[
                "plugin",
                "uninstall",
                NAME,
                "--scope",
                "user",
                "--keep-data",
            ],
            false,
        )
        .await?;
        Ok(())
    }

    async fn remove_owned(
        &self,
        cx: &InstallContext,
        seen: &Observed,
    ) -> Result<(), InstallFailure> {
        if seen.plugin.is_some() {
            self.uninstall(cx).await?;
        }
        if seen.market.is_some() {
            self.call(
                cx,
                &[
                    "plugin",
                    "marketplace",
                    "remove",
                    "reviewq",
                    "--scope",
                    "user",
                ],
                false,
            )
            .await?;
        }
        let remaining = self.observe(cx).await?;
        if remaining.plugin.is_some() || remaining.market.is_some() {
            return Err("ReviewQ registrations remain in Claude Code.".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Market {
    source: String,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plugin {
    scope: String,
    version: String,
    enabled: bool,
    install_path: PathBuf,
    read_from_folder: Option<PathBuf>,
    folder_version: Option<String>,
    #[serde(default)]
    errors: Vec<String>,
}

struct Observed {
    market: Option<Market>,
    plugin: Option<Plugin>,
}

impl Observed {
    fn loaded(
        &self,
        cx: &InstallContext,
        release: ReleaseEntry<'_>,
        wanted: &Registration,
    ) -> bool {
        self.market
            .as_ref()
            .is_some_and(|market| matches_market(market, cx, release))
            && self.plugin.as_ref().is_some_and(|plugin| {
                plugin.enabled
                    && plugin.errors.is_empty()
                    && plugin.version == wanted.version
                    && plugin
                        .folder_version
                        .as_deref()
                        .is_none_or(|version| version == wanted.version)
            })
    }
}

fn plan(cx: &InstallContext, executable: PathBuf) -> Result<Registration, InstallFailure> {
    #[derive(Deserialize)]
    struct Manifest {
        name: String,
        version: String,
    }
    let path = bundle_root(cx)?.join("hosts/claude/plugin/.claude-plugin/plugin.json");
    let mut text = Vec::new();
    open_regular(&path, &REGULAR)
        .map_err(refused_file(&path))?
        .0
        .take(16 * 1024 + 1)
        .read_to_end(&mut text)?;
    if text.len() > 16 * 1024 {
        return Err("Claude plugin manifest exceeds its limit.".into());
    }
    let value: Manifest = serde_json::from_slice(&text)?;
    if value.name != "reviewq"
        || value.version.len() > 128
        || value.version.is_empty()
        || !value
            .version
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b".+-".contains(&ch))
    {
        return Err("Invalid ReviewQ plugin identity.".into());
    }
    Ok(Registration {
        executable,
        home: cx.agent_home.clone(),
        version: value.version,
    })
}

async fn validate(cx: &InstallContext, next: &Registration) -> Result<(), InstallFailure> {
    let config = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&cx.state)?;
    let isolated = Registration {
        home: config.path().to_owned(),
        ..next.clone()
    };
    let market = bundle_root(cx)?.join("hosts/claude");
    for directory in [&market, &market.join("plugin")] {
        isolated
            .call(
                cx,
                &[
                    "plugin",
                    "validate",
                    "--strict",
                    "--json",
                    string(directory)?,
                ],
                false,
            )
            .await?;
    }
    Ok(())
}

async fn preflight(
    cx: &InstallContext,
    old: Option<ReleaseEntry<'_>>,
    next: ReleaseEntry<'_>,
    pending: bool,
) -> Result<(), InstallFailure> {
    let before = registration(old)?;
    let after = registration(Some(next))?;
    if let Some(old) = &before
        && after.as_ref().is_none_or(|next| next.home != old.home)
    {
        return Err(
            "Restore the installed Claude Code home and executable before updating ReviewQ.".into(),
        );
    }
    if let Some(host) = after.as_ref().or(before.as_ref()) {
        let seen = host.observe(cx).await?;
        ownership(cx, &seen, old, pending.then_some(next))?;
    }
    Ok(())
}

async fn activate(
    cx: &InstallContext,
    old: Option<ReleaseEntry<'_>>,
    next: ReleaseEntry<'_>,
) -> Result<(), InstallFailure> {
    let Some(host) = registration(Some(next))? else {
        return Ok(());
    };
    let mut seen = host.observe(cx).await?;
    ownership(cx, &seen, old, Some(next))?;
    if seen.loaded(cx, next, &host) {
        return Ok(());
    }
    let stable = marketplace(cx);
    if seen.market.as_ref().is_some_and(|market| {
        market.path.as_ref() != Some(&stable)
            && market.path.as_ref() != Some(&release_marketplace(cx, next))
    }) {
        host.remove_owned(cx, &seen).await?;
        seen = host.observe(cx).await?;
    }
    if seen.market.is_some() && seen.plugin.is_some() {
        let _ = host
            .call(cx, &["plugin", "marketplace", "update", "reviewq"], true)
            .await?;
        let _ = host
            .call(cx, &["plugin", "update", NAME, "--scope", "user"], true)
            .await?;
        seen = host.observe(cx).await?;
        ownership(cx, &seen, old, Some(next))?;
        if seen.loaded(cx, next, &host) {
            return Ok(());
        }
        if seen.plugin.is_some() {
            host.uninstall(cx).await?;
        }
    }
    host.call(
        cx,
        &[
            "plugin",
            "install",
            "reviewq",
            "--marketplace",
            string(&stable)?,
            "--scope",
            "user",
        ],
        false,
    )
    .await?;
    let observed = host.observe(cx).await?;
    ownership(cx, &observed, None, Some(next))?;
    if !observed.loaded(cx, next, &host) {
        return Err(
            "Claude Code could not confirm the installed ReviewQ source and version.".into(),
        );
    }
    Ok(())
}

async fn remove(cx: &InstallContext, previous: ReleaseEntry<'_>) -> Result<(), InstallFailure> {
    let Some(host) = registration(Some(previous))? else {
        return Ok(());
    };
    let seen = host.observe(cx).await?;
    ownership(cx, &seen, Some(previous), None)?;
    host.remove_owned(cx, &seen).await
}

fn ownership(
    cx: &InstallContext,
    actual: &Observed,
    old: Option<ReleaseEntry<'_>>,
    next: Option<ReleaseEntry<'_>>,
) -> Result<(), InstallFailure> {
    let candidates = [old, next];
    if let Some(market) = actual.market.as_ref()
        && !candidates
            .into_iter()
            .flatten()
            .any(|release| matches_market(market, cx, release))
    {
        return Err(conflict(market.path.as_deref().unwrap_or(&cx.agent_home)));
    }
    let hosts = candidates
        .into_iter()
        .flatten()
        .map(|release| registration(Some(release)))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(plugin) = actual.plugin.as_ref()
        && (actual.market.is_none()
            || plugin.scope != "user"
            || !hosts.iter().flatten().any(|host| {
                plugin.version == host.version
                    && plugin.install_path.starts_with(host.home.join("plugins"))
                    && plugin.read_from_folder.as_ref().is_none_or(|path| {
                        *path == marketplace(cx).join("plugin")
                            || candidates.into_iter().flatten().any(|release| {
                                *path == release_marketplace(cx, release).join("plugin")
                            })
                    })
            }))
    {
        return Err(conflict(&plugin.install_path));
    }
    Ok(())
}

fn matches_market(market: &Market, cx: &InstallContext, release: ReleaseEntry<'_>) -> bool {
    release.record.is_some()
        && market.source == "directory"
        && market.path.as_ref().is_some_and(|path| {
            *path == marketplace(cx) || *path == release_marketplace(cx, release)
        })
}

/// The registration `release` recorded, `None` when that release did not set Claude Code up.
fn registration(release: Option<ReleaseEntry<'_>>) -> Result<Option<Registration>, InstallFailure> {
    release.and_then(|item| item.record).map(decode).transpose()
}

fn decode(record: &AgentRecord) -> Result<Registration, InstallFailure> {
    Ok(Registration::deserialize(&record.0)?)
}

fn bundle_root(cx: &InstallContext) -> Result<&Path, InstallFailure> {
    cx.bundle_root
        .as_deref()
        .ok_or_else(|| "Missing release.".into())
}

fn marketplace(cx: &InstallContext) -> PathBuf {
    cx.data_dir.join("current/hosts/claude")
}

fn release_marketplace(cx: &InstallContext, release: ReleaseEntry<'_>) -> PathBuf {
    cx.data_dir
        .join("releases")
        .join(release.release)
        .join("hosts/claude")
}

/// The staged plugin and marketplace name ReviewQ, and the marketplace's ReviewQ entry finds
/// the plugin in its `plugin` folder.
fn check_identity(staged: &Path) -> Result<(), InstallFailure> {
    let read = |path| -> Option<Value> {
        serde_json::from_slice(&std::fs::read(staged.join(path)).ok()?).ok()
    };
    let (Some(plugin), Some(market)) = (read(PLUGIN), read(MARKETPLACE)) else {
        return Err(IDENTITY.into());
    };
    let entry = market["plugins"]
        .as_array()
        .and_then(|plugins| plugins.iter().find(|entry| entry["name"] == "reviewq"));
    if plugin["name"] != "reviewq"
        || market["name"] != "reviewq"
        || entry.is_none_or(|entry| entry["source"] != "./plugin")
    {
        return Err(IDENTITY.into());
    }
    Ok(())
}

/// Claude Code's strict check of the staged marketplace and of its plugin, run in a new folder
/// that is the program's working folder, home and Claude Code home, with only `PATH` passed on.
/// `REVIEWQ_PACKAGE_CLAUDE` names the program, or `skip`; without it, the user's
/// `~/.local/bin/claude`, and no check when that is missing.
async fn check_release(marketplace: &Path) -> Result<(), InstallFailure> {
    let selected = std::env::var_os(RELEASE_CLAUDE).filter(|value| !value.is_empty());
    if selected.as_deref() == Some("skip".as_ref()) {
        println!("Claude validation skipped.");
        return Ok(());
    }
    let executable = match &selected {
        Some(selected) => PathBuf::from(selected),
        None => {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin/claude")
        }
    };
    if !executable.exists() {
        if selected.is_some() {
            return Err(format!("{RELEASE_CLAUDE} does not exist").into());
        }
        println!("Claude validation unavailable. Set {RELEASE_CLAUDE} to select the host.");
        return Ok(());
    }
    let executable = std::path::absolute(executable)?;
    let config = tempfile::Builder::new()
        .prefix("reviewq-claude-validate.")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let verify = async |args: &[&std::ffi::OsStr]| -> Result<String, InstallFailure> {
        let mut command = Command::new(&executable);
        command
            .args(args)
            .current_dir(config.path())
            .env_clear()
            .env("HOME", config.path())
            .env(DESCRIPTOR.home.variable, config.path());
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        Ok(run_command(command, true).await?.checked(false)?.1)
    };
    let version = verify(&["--version".as_ref()]).await?;
    for directory in [marketplace, &marketplace.join("plugin")] {
        let result: Value = serde_json::from_str(
            &verify(&[
                "plugin".as_ref(),
                "validate".as_ref(),
                "--strict".as_ref(),
                "--json".as_ref(),
                directory.as_os_str(),
            ])
            .await?,
        )?;
        if result["success"] != true {
            return Err("Claude strict validation failed.".into());
        }
    }
    println!("Claude strict marketplace and plugin validation passed ({version})");
    Ok(())
}

fn string(path: &Path) -> Result<&str, InstallFailure> {
    path.to_str()
        .ok_or_else(|| "Claude Code plugin paths must be UTF-8.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code's plugin check refuses a `$.state` key the scripts keep that the manifest's
    /// types file does not declare, and `install` runs that check: every key the presence
    /// script names is declared, and the manifest names the file.
    #[test]
    fn every_state_key_the_plugin_keeps_is_declared_in_its_types() {
        let script = include_str!("plugin/plugin/hooks/presence.js");
        let types = include_str!("plugin/plugin/state.d.ts");
        let declared = types.split_once("interface PluginState").unwrap().1;
        let keys: Vec<&str> = script
            .lines()
            .filter_map(|line| {
                line.split_once("{ plugin: \"reviewq\", key: \"")?
                    .1
                    .split('"')
                    .next()
            })
            .collect();
        assert!(!keys.is_empty());
        for key in keys {
            assert!(declared.contains(&format!("      {key}: ")), "{key}");
        }
        let manifest: Value =
            serde_json::from_str(include_str!("plugin/plugin/.claude-plugin/plugin.json")).unwrap();
        assert_eq!(manifest["types"], "./state.d.ts");
    }

    /// The unit names Claude Code's home only when `CLAUDE_CONFIG_DIR` named it, and unsets
    /// the variable otherwise.
    #[test]
    fn the_unit_names_the_claude_home_only_when_its_variable_did() {
        for explicit in [true, false] {
            let home = PathBuf::from("/home/someone");
            let cx = InstallContext {
                data_dir: home.join(".local/share/reviewq"),
                launcher: home.join(".local/bin/reviewq"),
                state: home.join(".local/state/reviewq"),
                config: home.join(".config/reviewq"),
                agent_home: home.join(".claude"),
                user_home: home,
                agent_home_is_explicit: explicit,
                agent_command: None,
                bundle_root: None,
                mcp_url: None,
                daemon: None,
            };
            let setting = ClaudeInstaller.unit_setting(&cx);
            assert_eq!(setting.key, "CLAUDE_CONFIG_DIR");
            assert_eq!(setting.value, explicit.then_some(cx.agent_home));
        }
    }

    #[test]
    fn only_reviewqs_entry_of_a_claude_list_has_to_be_readable() -> Result<(), InstallFailure> {
        let listed = |own: serde_json::Value| {
            vec![
                serde_json::json!({"id": "privacy@builtin", "version": "unknown", "enabled": true}),
                own,
                serde_json::json!("a shape of some later version"),
            ]
        };
        let plugin: Option<Plugin> = own(
            listed(
                serde_json::json!({"id": NAME, "scope": "user", "version": "1", "enabled": true,
                "installPath": "/claude/plugins/reviewq"}),
            ),
            "id",
            NAME,
        )?;
        assert_eq!(plugin.map(|plugin| plugin.version).as_deref(), Some("1"));
        // ReviewQ's own entry still has to be whole.
        assert!(own::<Plugin>(listed(serde_json::json!({"id": NAME})), "id", NAME).is_err());
        assert!(own::<Plugin>(listed(serde_json::json!({})), "id", NAME)?.is_none());
        Ok(())
    }
}
