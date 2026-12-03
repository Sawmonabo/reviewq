//! What each agent does when ReviewQ is installed, started and uninstalled. The installer calls
//! these phases at fixed points, for every agent in the list's order, and prints what they
//! report.

use std::borrow::Cow;
use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::tools::ToolNames;
use serde::{Deserialize, Serialize};

use crate::providers::agents::commands::DaemonClient;

pub mod files;

/// A failure an installer step hands on: today's error type of the command-line program.
pub type InstallFailure = Box<dyn StdError + Send + Sync>;

/// What a phase reads for one agent: ReviewQ's folders, the agent's home and program, the
/// release being installed and, once the new service answers, how to reach it.
#[derive(Clone)]
pub struct InstallContext {
    /// ReviewQ's data directory.
    pub data_dir: PathBuf,
    /// The installed launcher, `~/.local/bin/reviewq`.
    pub launcher: PathBuf,
    /// ReviewQ's state folder, which holds the install record and the installation lock.
    pub state: PathBuf,
    /// ReviewQ's configuration folder.
    pub config: PathBuf,
    /// The user's home folder.
    pub user_home: PathBuf,
    /// The agent's home folder, from its variable or its folder under the user's home.
    pub agent_home: PathBuf,
    /// Whether the agent's variable named the home. In a rollback, read from the previous
    /// unit's bytes.
    pub agent_home_is_explicit: bool,
    /// The agent's program, when it is found.
    pub agent_command: Option<PathBuf>,
    /// The release being installed.
    pub bundle_root: Option<PathBuf>,
    /// The new service's MCP address, once it answers.
    pub mcp_url: Option<String>,
    /// The new service, once it answers.
    pub daemon: Option<Arc<dyn DaemonClient>>,
}

/// What one agent keeps in the install record between runs; only that agent reads it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct AgentRecord(pub serde_json::Value);

/// One release as an agent sees it: the release's ID, its folder under `releases/`, and this
/// agent's record in it, `None` when that release did not set the agent up.
#[derive(Clone, Copy)]
pub struct ReleaseEntry<'a> {
    pub release: &'a str,
    pub record: Option<&'a AgentRecord>,
}

/// Where a printed line goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stream {
    Out,
    Err,
}

/// What a phase printed, and what an uninstall left in place by rule.
#[derive(Default)]
pub struct InstallReport {
    /// In printing order across standard output and standard error.
    pub lines: Vec<(Stream, String)>,
    /// `after_start` only: printed after the installer's own lines, last of all.
    pub closing: Vec<(Stream, String)>,
    /// `remove` only: entries a rule kept in place, such as a `hooks.json` the user changed.
    pub kept: Vec<PathBuf>,
}

/// A link the agent keeps in a folder of its own, pointing into the active release. The
/// installer checks, swaps and removes it with the release's other links.
pub struct OwnedLink {
    pub path: PathBuf,
    /// The link's target inside the release, reached through `current`.
    pub target: &'static str,
}

/// The agent's one environment setting in the service unit and in the uninstall job; `None`
/// unsets the key.
#[derive(Clone)]
pub struct UnitSetting {
    pub key: &'static str,
    pub value: Option<PathBuf>,
}

/// A name the agent owns directly in one of ReviewQ's folders, a file or a folder with all
/// it holds.
#[derive(Clone, Copy)]
pub enum OwnedFile {
    /// In the data directory.
    Data(&'static str),
    /// In the state folder.
    State(&'static str),
}

/// One file an agent needs in a release, at its path inside the release.
pub struct ReleaseFile {
    pub path: &'static str,
    pub contents: Cow<'static, [u8]>,
}

/// What the release being built gives an agent's files: the release's version and the provider
/// names its tool texts are written with.
#[derive(Clone, Copy)]
pub struct ReleaseContext<'a> {
    pub version: &'a str,
    pub tools: &'a ToolNames,
}

/// A phase's failure: the error, with the lines the phase printed before it failed, which the
/// installer prints first so they stay on screen.
pub struct InstallError {
    pub printed: Vec<(Stream, String)>,
    pub error: InstallFailure,
}

impl<E: Into<InstallFailure>> From<E> for InstallError {
    fn from(error: E) -> Self {
        Self {
            printed: Vec::new(),
            error: error.into(),
        }
    }
}

/// One agent's install steps. Each phase has a default that does nothing where the agent has
/// no such step; the installer calls them for every agent in the list's order.
pub trait AgentInstaller: Sync {
    /// The agent's record for the release being installed; `None` when the agent is
    /// unavailable, as when its program is not found.
    fn plan<'a>(
        &'a self,
        cx: &'a InstallContext,
    ) -> BoxFuture<'a, Result<Option<AgentRecord>, InstallError>>;

    /// Checks the release's own files for the agent before anything is staged.
    fn check<'a>(
        &'a self,
        _cx: &'a InstallContext,
        _next: &'a AgentRecord,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async { Ok(()) })
    }

    /// Refuses an entry of the agent's that neither release owns, before the first pass
    /// changes anything and again in the second, with `retry` set.
    fn preflight<'a>(
        &'a self,
        _cx: &'a InstallContext,
        _old: Option<ReleaseEntry<'a>>,
        _next: ReleaseEntry<'a>,
        _retry: bool,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async { Ok(()) })
    }

    /// Switches the agent to `next` before the service is reloaded. A rollback calls it with
    /// the failed release as `old` and the previous one as `next`.
    fn activate<'a>(
        &'a self,
        _cx: &'a InstallContext,
        _old: Option<ReleaseEntry<'a>>,
        _next: ReleaseEntry<'a>,
    ) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async { Ok(()) })
    }

    /// Runs once the new service answers; `next` is `None` when the agent is unavailable.
    fn after_start<'a>(
        &'a self,
        cx: &'a InstallContext,
        next: Option<&'a AgentRecord>,
    ) -> BoxFuture<'a, InstallReport>;

    /// Takes the agent's entries away on uninstall; `installed` is `None` when no release is
    /// active.
    fn remove<'a>(
        &'a self,
        cx: &'a InstallContext,
        installed: Option<ReleaseEntry<'a>>,
    ) -> BoxFuture<'a, Result<InstallReport, InstallError>>;

    /// Repairs what the installed service finds undone after it starts, taking the
    /// installation lock through `lock` when it must change anything.
    fn repair_after_start(
        &self,
        _cx: InstallContext,
        _lock: Arc<dyn InstallLock>,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    /// The link the agent keeps for the release that recorded `record`.
    fn owned_link(&self, _record: &AgentRecord) -> Option<OwnedLink> {
        None
    }

    /// The agent's setting in the service unit and the uninstall job.
    fn unit_setting(&self, cx: &InstallContext) -> UnitSetting;

    /// An earlier release's unit: the settings to try, in order, when verifying it.
    fn earlier_unit_settings(
        &self,
        cx: &InstallContext,
        _record: Option<&AgentRecord>,
    ) -> Vec<UnitSetting> {
        vec![self.unit_setting(cx)]
    }

    /// The names the agent owns in the data and state folders.
    fn owned_files(&self) -> &'static [OwnedFile] {
        &[]
    }

    /// Checks the agent's files in a release staged at `staged` before the release is written.
    fn release_check<'a>(&'a self, _staged: &'a Path) -> BoxFuture<'a, Result<(), InstallError>> {
        Box::pin(async { Ok(()) })
    }

    /// Every file the agent needs in a release, at its path inside the release.
    fn release_files(&self, release: &ReleaseContext<'_>) -> Vec<ReleaseFile>;
}

/// The installation lock, as the installed service takes it after it starts.
pub trait InstallLock: Send + Sync {
    /// The lock, held until the guard is dropped; `None` while an install or uninstall still
    /// holds it.
    fn lock_after_start(&self) -> BoxFuture<'_, Result<Option<Box<dyn Send>>, InstallFailure>>;
}
