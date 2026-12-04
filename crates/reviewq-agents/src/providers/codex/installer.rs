//! Codex's install steps: the skill link, ReviewQ's hooks in `hooks.json` and Codex's trust
//! in them, and the Codex plugin that brings the management tools.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::installer::files::exists;
use reviewq_core::providers::agents::installer::{
    AgentInstaller, AgentRecord, InstallContext, InstallError, InstallFailure, InstallLock,
    InstallReport, OwnedFile, OwnedLink, ReleaseContext, ReleaseEntry, ReleaseFile, Stream,
    UnitSetting,
};
use reviewq_core::providers::agents::provider::HookApproval;
use reviewq_utils::text::with_full_stop;
use serde::Deserialize;
use serde_json::Value;

pub(crate) use self::hooks::trust_record;
use crate::providers::codex::commands::HOOKS_PENDING;
use crate::providers::codex::descriptor::DESCRIPTOR;
use crate::providers::codex::routes::{HOOKS, HOOKS_REPLY_LIMIT, HookReports};
use crate::providers::codex::{HookRevocation, approve_hooks, revoke_hooks};
use crate::providers::{content_version, manage_skill, stamp};

mod config_file;
mod hooks;
mod json_edit;
mod plugin;

/// A file of one of Codex's source folders beside this file, `plugin/` or `skills/`, at its
/// path under the matching folder of `hosts/codex/` in a release.
macro_rules! release_file {
    ($release:literal, $source:literal, $path:literal) => {
        ReleaseFile {
            path: concat!($release, $path),
            contents: Cow::Borrowed(include_bytes!(concat!($source, $path))),
        }
    };
}

/// Where the release keeps the skill the link in the Codex home points to.
const SKILL: &str = "hosts/codex/skills/reviewq";
/// Where a release keeps the marketplace Codex installs the plugin from, its list and the
/// plugin's manifest.
const MARKETPLACE: &str = "hosts/codex/marketplace/";
const MARKETPLACE_LIST: &str = "hosts/codex/marketplace/.agents/plugins/marketplace.json";
const PLUGIN: &str = "hosts/codex/marketplace/plugins/reviewq/.codex-plugin/plugin.json";
/// The refusal of a release whose plugin or marketplace is not ReviewQ's.
const IDENTITY: &str = "Invalid ReviewQ Codex plugin or marketplace identity.";

pub(crate) static INSTALLER: CodexInstaller = CodexInstaller;

pub(crate) struct CodexInstaller;

impl AgentInstaller for CodexInstaller {
    /// The skill link's path in the Codex home, when Codex is found.
    fn plan<'a>(
        &'a self,
        cx: &'a InstallContext,
    ) -> BoxFuture<'a, Result<Option<AgentRecord>, InstallError>> {
        Box::pin(async move {
            let Some(_) = cx.agent_command else {
                return Ok(None);
            };
            let skill = cx.agent_home.join("skills/reviewq");
            Ok(Some(AgentRecord(serde_json::to_value(skill)?)))
        })
    }

    /// The hooks are optional and are installed only after the new release has passed
    /// rollback and operational readiness. Their ownership survives an interrupted write,
    /// independently of the active release.
    fn after_start<'a>(
        &'a self,
        cx: &'a InstallContext,
        next: Option<&'a AgentRecord>,
    ) -> BoxFuture<'a, InstallReport> {
        Box::pin(async move {
            let has_codex = next.is_some();
            let codex_hooks = hooks::reconcile(cx, has_codex);
            let mut lines = Vec::new();
            if !has_codex {
                lines.push((Stream::Out, DESCRIPTOR.texts.install_unavailable.to_owned()));
            }
            let hooks_installed = match codex_hooks {
                Ok(hooks::Reconciled::Done) => has_codex,
                Ok(hooks::Reconciled::Kept { files, reason }) => {
                    for file in files {
                        lines.push((Stream::Err, kept_hook(&file, &reason)));
                    }
                    has_codex
                }
                Err(error) if has_codex => {
                    lines.push((
                        Stream::Err,
                        format!(
                            "ReviewQ could not configure its Codex hooks. {} Reviews still file and close without them.",
                            with_full_stop(&error.to_string())
                        ),
                    ));
                    false
                }
                Err(error) => {
                    lines.push((
                        Stream::Err,
                        format!(
                            "ReviewQ preserved its previous Codex hooks. {}",
                            with_full_stop(&error.to_string())
                        ),
                    ));
                    false
                }
            };
            if let Some(executable) = cx.agent_command.as_deref().filter(|_| has_codex) {
                let mut printed = Vec::new();
                let installed = match cx.mcp_url.as_deref() {
                    Some(mcp_url) => plugin::install(cx, executable, mcp_url, &mut printed).await,
                    None => Err("The service's MCP address is unknown.".into()),
                };
                lines.append(&mut printed);
                lines.push(match installed {
                    Ok(plugin::Installed::Done) => (
                        Stream::Out,
                        "Start a new Codex session to load ReviewQ's tools.".to_owned(),
                    ),
                    Ok(plugin::Installed::Unsupported) => (
                        Stream::Out,
                        "This Codex has no plugin commands, so ReviewQ's tools are not in Codex. Update Codex and retry install.".to_owned(),
                    ),
                    Err(error) => (
                        Stream::Err,
                        format!(
                            "ReviewQ could not install its Codex plugin. {}",
                            with_full_stop(&error.to_string())
                        ),
                    ),
                });
            }
            if hooks_installed {
                match approve(cx).await {
                    Ok(HookApproval::Approved(count)) => lines.push((
                        Stream::Out,
                        format!(
                            "ReviewQ approved {count} of its Codex hooks in {}. Review or turn them off on Codex's /hooks screen.",
                            cx.agent_home.join("config.toml").display()
                        ),
                    )),
                    Ok(HookApproval::AlreadyTrusted) => {}
                    // Codex lists none of the entries just written when it will not run them.
                    Ok(HookApproval::NotListed | HookApproval::Unsupported) | Err(_) => {
                        if stop_hook_unreported(cx).await {
                            lines.push((Stream::Out, HOOKS_PENDING.to_owned()));
                        }
                    }
                }
            }
            InstallReport {
                lines,
                ..InstallReport::default()
            }
        })
    }

    /// Removes ReviewQ's hooks and Codex's trust in them, then the plugin and its
    /// marketplace, whether or not a release is active. What Codex refuses is reported and
    /// does not stop the uninstall.
    fn remove<'a>(
        &'a self,
        cx: &'a InstallContext,
        _installed: Option<ReleaseEntry<'a>>,
    ) -> BoxFuture<'a, Result<InstallReport, InstallError>> {
        Box::pin(async move {
            let mut lines = Vec::new();
            let kept = match retire_hooks(cx, &mut lines).await {
                Ok(kept) => kept,
                Err(error) => {
                    return Err(InstallError {
                        printed: lines,
                        error,
                    });
                }
            };
            if let Err(error) = plugin::remove(cx, cx.agent_command.as_deref(), &mut lines).await {
                return Err(InstallError {
                    printed: lines,
                    error,
                });
            }
            Ok(InstallReport {
                lines,
                kept,
                ..InstallReport::default()
            })
        })
    }

    /// Installs the plugin again when the release, the service's MCP address or the Codex
    /// home changed since it was last installed, or when Codex no longer has it.
    fn repair_after_start(
        &self,
        cx: InstallContext,
        lock: Arc<dyn InstallLock>,
    ) -> BoxFuture<'static, ()> {
        let (Some(executable), Some(mcp_url)) = (cx.agent_command.clone(), cx.mcp_url.clone())
        else {
            return Box::pin(async {});
        };
        Box::pin(async move { plugin::repair_after_start(cx, executable, mcp_url, &*lock).await })
    }

    fn owned_link(&self, record: &AgentRecord) -> Option<OwnedLink> {
        Some(OwnedLink {
            path: PathBuf::deserialize(&record.0).ok()?,
            target: SKILL,
        })
    }

    fn unit_setting(&self, cx: &InstallContext) -> UnitSetting {
        UnitSetting {
            key: DESCRIPTOR.home.variable,
            value: Some(cx.agent_home.clone()),
        }
    }

    fn owned_files(&self) -> &'static [OwnedFile] {
        &[
            OwnedFile::Data(plugin::FOLDER),
            OwnedFile::State(hooks::OWNERSHIP),
            OwnedFile::State(hooks::SERVICE_NOTE),
        ]
    }

    /// The marketplace and the plugin are ReviewQ's, and the marketplace finds the plugin in
    /// its own folder.
    fn release_check<'a>(&'a self, staged: &'a Path) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async move {
            let read = |path| -> Option<Value> {
                serde_json::from_slice(&std::fs::read(staged.join(path)).ok()?).ok()
            };
            let (Some(plugin), Some(market)) = (read(PLUGIN), read(MARKETPLACE_LIST)) else {
                return Err(IDENTITY.into());
            };
            let entry = market["plugins"]
                .as_array()
                .and_then(|plugins| plugins.iter().find(|entry| entry["name"] == "reviewq"));
            if plugin["name"] != "reviewq"
                || market["name"] != "reviewq"
                || entry.is_none_or(|entry| {
                    entry["source"]["source"] != "local"
                        || entry["source"]["path"] != "./plugins/reviewq"
                })
            {
                return Err(IDENTITY.into());
            }
            Ok(())
        })
    }

    /// The marketplace Codex installs the plugin from, with the management skill and the
    /// plugin's version stamped with what the marketplace holds, and the skill the Codex home
    /// links to. Codex copies the plugin into a folder named for its version, and `plugin add`
    /// replaces that copy at a new version or the same one.
    fn release_files(&self, release: &ReleaseContext<'_>) -> Vec<ReleaseFile> {
        let mut files = vec![
            release_file!(
                "hosts/codex/marketplace/",
                "plugin/",
                ".agents/plugins/marketplace.json"
            ),
            release_file!(
                "hosts/codex/marketplace/",
                "plugin/",
                "plugins/reviewq/.codex-plugin/plugin.json"
            ),
            manage_skill("hosts/codex/marketplace/plugins/reviewq/skills/reviewq-manage/SKILL.md"),
            release_file!("hosts/codex/skills/", "skills/", "reviewq/SKILL.md"),
            release_file!(
                "hosts/codex/skills/",
                "skills/",
                "reviewq/agents/openai.yaml"
            ),
        ];
        let version = Value::from(content_version(&files, MARKETPLACE, release.version));
        stamp(&mut files, PLUGIN, |plugin| {
            plugin.insert("version".into(), version);
        });
        files
    }
}

/// The command of the Codex hooks this installation writes.
pub(crate) fn hook_command(cx: &InstallContext) -> Option<String> {
    hooks::command(cx).ok()
}

/// Asks the Codex the context names to trust the hooks this installation wrote, and records
/// when a real approval wrote that trust.
async fn approve(cx: &InstallContext) -> Result<HookApproval, InstallFailure> {
    let executable = cx.agent_command.as_deref().ok_or("Codex is unavailable.")?;
    let command = hooks::command(cx)?;
    let asked = SystemTime::now();
    let approval = approve_hooks(executable, &cx.agent_home, &command).await?;
    if let HookApproval::Approved(_) = approval {
        // A time that could not be written stays as it was, which can only keep a notice away.
        let _ = hooks::note_trusted(&cx.state, asked);
    }
    Ok(approval)
}

/// Whether the new service has never had a Codex `Stop` hook report. A service that cannot
/// say counts as never.
async fn stop_hook_unreported(cx: &InstallContext) -> bool {
    #[derive(Deserialize)]
    struct Reply {
        data: HookReports,
    }
    let reported = async {
        let daemon = cx.daemon.as_ref().ok_or("The service is unknown.")?;
        let body = daemon.control_get(HOOKS, HOOKS_REPLY_LIMIT).await?;
        Ok::<_, InstallFailure>(
            serde_json::from_slice::<Reply>(&body)?
                .data
                .stop_hook_reported,
        )
    };
    !reported.await.unwrap_or(false)
}

/// Removes ReviewQ's Codex hooks while uninstalling and returns the `hooks.json` files that
/// still hold an entry it could not remove, usually because the user changed it, after
/// saying what to remove there. Codex's trust in them is removed first, while Codex still
/// lists them; when that fails, one line says so. The uninstall continues. Fails when the
/// ownership file cannot be written or removed.
async fn retire_hooks(
    cx: &InstallContext,
    lines: &mut Vec<(Stream, String)>,
) -> Result<Vec<PathBuf>, InstallFailure> {
    if exists(&cx.agent_home.join("hooks.json"))? {
        let config = cx.agent_home.join("config.toml");
        match revoke(cx).await {
            Ok(HookRevocation::Revoked(count)) => lines.push((
                Stream::Out,
                format!(
                    "ReviewQ removed Codex's approval of {count} of its hooks from {}.",
                    config.display()
                ),
            )),
            Ok(HookRevocation::NoneTrusted | HookRevocation::NotListed) => {}
            Ok(HookRevocation::Unsupported) => lines.push((
                Stream::Err,
                format!(
                    "This Codex cannot say which hooks it trusts, so any approval of ReviewQ's hooks stays in {}.",
                    config.display()
                ),
            )),
            Err(error) => lines.push((
                Stream::Err,
                format!(
                    "ReviewQ could not remove Codex's approval of its hooks from {}. {}",
                    config.display(),
                    with_full_stop(&error.to_string())
                ),
            )),
        }
    }
    match hooks::reconcile(cx, false)? {
        hooks::Reconciled::Done => Ok(Vec::new()),
        hooks::Reconciled::Kept { files, reason } => {
            for file in &files {
                lines.push((Stream::Err, kept_hook(file, &reason)));
            }
            Ok(files)
        }
    }
}

/// Asks the Codex the context names to remove its trust in this installation's hooks.
async fn revoke(cx: &InstallContext) -> Result<HookRevocation, InstallFailure> {
    let executable = cx.agent_command.as_deref().ok_or("Codex is unavailable.")?;
    let command = hooks::command(cx)?;
    Ok(revoke_hooks(executable, &cx.agent_home, &command).await?)
}

/// The line for a `hooks.json` that still holds a hook of ReviewQ's it could not remove.
fn kept_hook(file: &std::path::Path, reason: &InstallFailure) -> String {
    format!(
        "ReviewQ could not remove a Codex hook of its own from {}. {} Remove the hook there that runs ReviewQ's launcher and leave the others.",
        file.display(),
        with_full_stop(&reason.to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unit names Codex's home whether or not `CODEX_HOME` named it.
    #[test]
    fn the_unit_always_names_the_codex_home() {
        for explicit in [true, false] {
            let home = PathBuf::from("/home/someone");
            let cx = InstallContext {
                data_dir: home.join(".local/share/reviewq"),
                launcher: home.join(".local/bin/reviewq"),
                state: home.join(".local/state/reviewq"),
                config: home.join(".config/reviewq"),
                agent_home: home.join(".codex"),
                user_home: home,
                agent_home_is_explicit: explicit,
                agent_command: None,
                bundle_root: None,
                mcp_url: None,
                daemon: None,
            };
            let setting = CodexInstaller.unit_setting(&cx);
            assert_eq!(setting.key, "CODEX_HOME");
            assert_eq!(setting.value, Some(cx.agent_home));
        }
    }
}
