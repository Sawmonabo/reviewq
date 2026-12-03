//! ReviewQ's Codex plugin, which brings the management tools to every Codex conversation. The
//! release ships the marketplace's static files; the installer assembles the marketplace in the
//! data directory with the `.mcp.json` that names this service's MCP address and header helper, and
//! installs it into the Codex home the hooks go into with Codex's own plugin commands, which
//! write Codex's config. ReviewQ never edits that config itself.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use data_encoding::HEXLOWER;
use reviewq_core::providers::agents::installer::files::{
    REGULAR, ensure_dir, exists, parent, read_json, refused_file, sync, write_json,
};
use reviewq_core::providers::agents::installer::{
    InstallContext, InstallFailure, InstallLock, Stream,
};
use reviewq_platform::process::run_command;
use reviewq_utils::fs::{open_regular, write_atomic};
use reviewq_utils::process::TextOutput;
use reviewq_utils::text::with_full_stop;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::hooks;
use crate::providers::codex::MCP_SERVER;
use crate::providers::own;

/// The assembled marketplace's folder in the data directory.
pub(super) const FOLDER: &str = "codex-marketplace";
/// The marketplace's name, and the plugin's ID in Codex.
const MARKETPLACE: &str = "reviewq";
const PLUGIN: &str = "reviewq@reviewq";
/// Where the release keeps the marketplace's static files.
const SOURCE: &str = "current/hosts/codex/marketplace";
/// The static files, by their path in the marketplace.
const STATIC: [&str; 3] = [
    ".agents/plugins/marketplace.json",
    "plugins/reviewq/.codex-plugin/plugin.json",
    "plugins/reviewq/skills/reviewq-manage/SKILL.md",
];
const PLUGIN_FOLDER: &str = "plugins/reviewq";
const MANIFEST: &str = "plugins/reviewq/.codex-plugin/plugin.json";
/// The largest static file ReviewQ reads.
const FILE_LIMIT: u64 = 1024 * 1024;
/// Inside the marketplace folder, the record of the installation: a `Stamp`.
const STAMP: &str = ".reviewq-installed";

/// What `install` did.
pub(super) enum Installed {
    /// Codex lists ReviewQ's marketplace and the plugin at the release's version.
    Done,
    /// This Codex has no plugin commands.
    Unsupported,
}

/// The Codex home ReviewQ put the plugin into and, once Codex confirmed it there, the digest
/// of what it installed. The home is recorded before Codex is asked, so an earlier home is
/// cleared even after an install that stopped part way; the digest only after Codex confirmed
/// the plugin, so a repair at the next start finishes such an install. `uncleared` holds the
/// earlier homes ReviewQ could not yet take the plugin out of, tried again by the next
/// install and by the uninstall.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    home: PathBuf,
    uncleared: Vec<PathBuf>,
    digest: Option<String>,
}

impl Stamp {
    /// The record in `folder`. One that cannot be read records nothing: the next install
    /// writes it again.
    fn read(folder: &Path) -> Option<Self> {
        read_json(&folder.join(STAMP)).ok().flatten()
    }

    fn write(&self, folder: &Path) -> Result<(), InstallFailure> {
        write_json(&folder.join(STAMP), self)
    }
}

/// The Codex homes other than `current` that `folder` records ReviewQ put the plugin into and
/// that are still there.
fn earlier_homes(folder: &Path, current: &Path) -> Vec<PathBuf> {
    let Some(stamp) = Stamp::read(folder) else {
        return Vec::new();
    };
    let mut homes = Vec::new();
    for home in std::iter::once(stamp.home).chain(stamp.uncleared) {
        if home != current && home.is_dir() && !homes.contains(&home) {
            homes.push(home);
        }
    }
    homes
}

/// The marketplace's folder by its real path, which is how Codex names a marketplace's root
/// and its plugins' sources. A data directory that cannot be resolved, as when it is gone,
/// keeps the name it has.
fn real_folder(cx: &InstallContext) -> PathBuf {
    cx.data_dir
        .canonicalize()
        .unwrap_or_else(|_| cx.data_dir.clone())
        .join(FOLDER)
}

/// The marketplace this release and service want: every file with its bytes, the plugin's
/// version, and a digest of both and of the Codex home they are installed into.
struct Wanted {
    files: Vec<(&'static str, Vec<u8>)>,
    version: String,
    digest: String,
}

impl Wanted {
    fn read(cx: &InstallContext, mcp_url: &str) -> Result<Self, InstallFailure> {
        let source = cx.data_dir.join(SOURCE);
        let mut files = Vec::with_capacity(STATIC.len() + 1);
        for path in STATIC {
            let mut bytes = Vec::new();
            let file = source.join(path);
            open_regular(&file, &REGULAR)
                .map_err(refused_file(&file))?
                .0
                .take(FILE_LIMIT + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > FILE_LIMIT {
                return Err(format!("The Codex plugin's {path} exceeds its limit.").into());
            }
            files.push((path, bytes));
        }
        let manifest = files
            .iter()
            .find(|(path, _)| *path == MANIFEST)
            .ok_or("Missing the Codex plugin manifest.")?;
        let version = version(&manifest.1)?;
        // Codex runs the helper through a shell once per connection, so the command is one
        // string, quoted as the hook commands are.
        let helper = format!("{}mcp-headers", hooks::own_prefix(cx)?);
        // Codex connects to the address's `localhost` as the machine resolves it: IPv4 alone
        // where the hosts file names only `127.0.0.1`. Codex 0.172.0 waits for the server's
        // `tool_timeout_sec`, 300 seconds when it is unset, and this entry sets none, so
        // ReviewQ's answer within 60 seconds always reaches it. Codex asks its user about a
        // tool that declares no annotations, and refuses it in a session that cannot ask, so
        // the server annotates every tool it lists.
        let mut servers = serde_json::Map::new();
        servers.insert(
            MCP_SERVER.to_owned(),
            serde_json::json!({"type": "http", "url": mcp_url, "http_headers_helper": helper}),
        );
        let servers = serde_json::json!({ "mcpServers": servers });
        let mut mcp = serde_json::to_vec_pretty(&servers)?;
        mcp.push(b'\n');
        files.push(("plugins/reviewq/.mcp.json", mcp));
        let mut digest = Sha256::new();
        digest.update(cx.agent_home.as_os_str().as_encoded_bytes());
        for (path, bytes) in &files {
            for part in [path.as_bytes(), bytes] {
                digest.update((part.len() as u64).to_be_bytes());
                digest.update(part);
            }
        }
        Ok(Self {
            files,
            version,
            digest: HEXLOWER.encode(&digest.finalize()),
        })
    }

    /// Whether ReviewQ's record says the marketplace in `folder` was installed as this one
    /// wants, and the folder still holds its files.
    fn installed(&self, folder: &Path) -> bool {
        Stamp::read(folder).is_some_and(|stamp| stamp.digest.as_ref() == Some(&self.digest))
            && self
                .files
                .iter()
                .all(|(path, bytes)| fs::read(folder.join(path)).is_ok_and(|held| held == *bytes))
    }

    /// Replaces `folder` with this marketplace and `stamp`. It is assembled beside it first and
    /// swapped in whole, so no file of an earlier one stays behind, and the stamp goes in with
    /// it, so no crash leaves the folder without the record of the homes to clear.
    fn write(&self, folder: &Path, stamp: &Stamp) -> Result<(), InstallFailure> {
        let directory = parent(folder)?;
        let stage = tempfile::Builder::new()
            .prefix(".reviewq-stage-codex-")
            .tempdir_in(directory)?;
        for (path, bytes) in &self.files {
            let file = stage.path().join(path);
            ensure_dir(parent(&file)?, false)?;
            write_atomic(&file, bytes, false)?;
        }
        stamp.write(stage.path())?;
        let assembled = stage.path();
        if exists(folder)? {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                assembled,
                rustix::fs::CWD,
                folder,
                rustix::fs::RenameFlags::EXCHANGE,
            )?;
        } else {
            fs::rename(assembled, folder)?;
        }
        // The stage now holds the earlier marketplace, which goes with it.
        drop(stage);
        sync(directory)
    }
}

/// The plugin's version, which packaging stamps into its manifest.
fn version(manifest: &[u8]) -> Result<String, InstallFailure> {
    #[derive(Deserialize)]
    struct Manifest {
        name: String,
        version: String,
    }
    let manifest: Manifest = serde_json::from_slice(manifest)?;
    if manifest.name != "reviewq"
        || manifest.version.is_empty()
        || manifest.version.len() > 128
        || !manifest
            .version
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b".+-".contains(&ch))
    {
        return Err("Invalid ReviewQ Codex plugin identity.".into());
    }
    Ok(manifest.version)
}

/// What Codex says of its marketplace named `reviewq`.
enum Listing {
    /// This Codex has no plugin commands.
    Unsupported,
    /// It does not load, as when its folder is gone. Codex then lists no marketplace and no
    /// plugin at all, so ReviewQ's tools are not in Codex.
    Broken,
    /// Codex has none.
    Absent,
    /// It is ReviewQ's folder.
    Ours,
    /// It comes from somewhere else, named here.
    Other(String),
}

/// The Codex executable and the Codex home its plugin commands work in.
struct Codex<'a> {
    executable: &'a Path,
    cx: &'a InstallContext,
    home: &'a Path,
}

/// The array `list` of Codex's JSON `listed`, or `None` when the output is not a JSON object
/// with that array.
fn entries(listed: &str, list: &str) -> Option<Vec<Value>> {
    let mut listed: serde_json::Map<String, Value> = serde_json::from_str(listed).ok()?;
    match listed.remove(list) {
        Some(Value::Array(entries)) => Some(entries),
        _ => None,
    }
}

/// ReviewQ's entry among Codex's `entries`, by the `key` that names it. Only that entry is
/// decoded, so an entry of another shape, as from a remote marketplace, is never a reason to
/// fail; a failure names ReviewQ's entry.
fn entry<T: serde::de::DeserializeOwned>(
    entries: Vec<Value>,
    key: &str,
    name: &str,
) -> Result<Option<T>, InstallFailure> {
    own(entries, key, name)
        .map_err(|error| format!("Codex lists {name} in a way ReviewQ cannot read: {error}").into())
}

#[derive(Deserialize)]
struct Marketplace {
    root: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Plugin {
    version: String,
    installed: bool,
    source: PluginSource,
}

#[derive(Deserialize)]
struct PluginSource {
    path: PathBuf,
}

impl Plugin {
    /// Whether Codex has the plugin installed from ReviewQ's marketplace in `folder` at the
    /// version `wanted` names. Whether it is enabled is the user's choice and not counted.
    fn serves(&self, wanted: &Wanted, folder: &Path) -> bool {
        self.installed
            && self.version == wanted.version
            && self.source.path == folder.join(PLUGIN_FOLDER)
    }
}

/// ReviewQ's plugin among the installed ones of Codex's JSON plugin list `listed`.
fn listed_plugin(listed: &str) -> Result<Option<Plugin>, InstallFailure> {
    let installed =
        entries(listed, "installed").ok_or("Codex's plugin list is not the JSON ReviewQ reads.")?;
    entry(installed, "pluginId", PLUGIN)
}

impl Codex<'_> {
    async fn call(&self, args: &[&str]) -> Result<TextOutput, InstallFailure> {
        let mut command = Command::new(self.executable);
        command
            .args(args)
            .current_dir(&self.cx.state)
            .env("CODEX_HOME", self.home);
        Ok(run_command(command, true).await?)
    }

    /// Runs `args` and returns its output, or fails with Codex's own reason.
    async fn must(&self, args: &[&str]) -> Result<String, InstallFailure> {
        Ok(self.call(args).await?.checked(false)?.1)
    }

    /// What Codex says of its marketplace named `reviewq`, compared with ReviewQ's `folder`.
    /// When one of its marketplaces does not load, Codex lists none and names the failing ones
    /// on its error output.
    async fn marketplace(&self, folder: &Path) -> Result<Listing, InstallFailure> {
        let listed = self
            .call(&["plugin", "marketplace", "list", "--json"])
            .await?;
        if listed.success {
            // A Codex that does not list marketplaces as JSON has no plugin commands to use.
            let Some(markets) = entries(&listed.output, "marketplaces") else {
                return Ok(Listing::Unsupported);
            };
            let market = entry::<Marketplace>(markets, "name", MARKETPLACE)?;
            return Ok(match market.map(|market| market.root) {
                None => Listing::Absent,
                Some(Some(root)) if root == folder => Listing::Ours,
                Some(Some(root)) => Listing::Other(root.display().to_string()),
                Some(None) => Listing::Other("a marketplace without a folder".to_owned()),
            });
        }
        if listed.errors.contains(&format!("- `{MARKETPLACE}` at ")) {
            return Ok(Listing::Broken);
        }
        if !self
            .call(&["plugin", "marketplace", "--help"])
            .await?
            .success
        {
            return Ok(Listing::Unsupported);
        }
        Err(format!(
            "Codex could not list its plugin marketplaces: {}",
            listed.reason()
        )
        .into())
    }

    /// Removes ReviewQ's plugin and the marketplace named `reviewq` from Codex. Both are tried
    /// and every failure is named: when the marketplace does not load, Codex lists no plugin,
    /// and a plugin removal that fails must not keep the marketplace there.
    async fn forget(&self) -> Result<(), InstallFailure> {
        let plugin = self.must(&["plugin", "remove", PLUGIN]).await;
        let marketplace = self
            .must(&["plugin", "marketplace", "remove", MARKETPLACE])
            .await;
        let failed = [("plugin", plugin), ("marketplace", marketplace)]
            .into_iter()
            .filter_map(|(what, removed)| {
                removed
                    .err()
                    .map(|error| format!("removing the {what}: {error}"))
            })
            .collect::<Vec<_>>();
        if failed.is_empty() {
            return Ok(());
        }
        Err(with_full_stop(&format!("Codex failed {}", failed.join("; "))).into())
    }

    /// ReviewQ's plugin as Codex lists it, asked for ReviewQ's marketplace alone: Codex's
    /// full list also reads its remote marketplace catalog and can wait on it past ReviewQ's
    /// limit, which naming a local marketplace skips. Every Codex that lists plugins as JSON
    /// also takes `--marketplace`, so there is no full list to fall back to.
    async fn plugin(&self) -> Result<Option<Plugin>, InstallFailure> {
        let listed = self
            .must(&["plugin", "list", "--json", "--marketplace", MARKETPLACE])
            .await?;
        listed_plugin(&listed)
    }
}

/// Assembles the marketplace for the service at `mcp_url` and installs the plugin with the
/// Codex at `executable`, then confirms from Codex's own lists that its marketplace is this
/// folder and the plugin is installed at the release's version; whether it is enabled stays the
/// user's choice. The marketplace is added only when Codex does not list it. Running it again
/// refreshes Codex's copy, and takes the plugin out of the Codex home it was installed into
/// before, when that home changed. Fails, changing nothing in Codex, when Codex already has
/// another marketplace by ReviewQ's name.
pub(super) async fn install(
    cx: &InstallContext,
    executable: &Path,
    mcp_url: &str,
    printed: &mut Vec<(Stream, String)>,
) -> Result<Installed, InstallFailure> {
    let folder = real_folder(cx);
    let home = &cx.agent_home;
    let codex = Codex {
        executable,
        cx,
        home,
    };
    // A record that does not load, such as one an earlier data directory or an uninstall that
    // could not ask Codex left, is ReviewQ's to replace; a marketplace that loads may be
    // someone else's.
    let in_codex = match codex.marketplace(&folder).await? {
        Listing::Unsupported => return Ok(Installed::Unsupported),
        Listing::Broken => {
            codex.forget().await?;
            false
        }
        Listing::Other(root) => {
            return Err(format!(
                "Codex already has a marketplace named {MARKETPLACE} from {root}."
            )
            .into());
        }
        Listing::Absent => false,
        // Codex names the folder, which the swap below keeps, so it reads the new files there.
        Listing::Ours => true,
    };
    // Earlier homes are cleared before the folder that records them is replaced. One that
    // cannot be cleared stays in the record for the next try, and does not keep the plugin
    // from this home.
    let mut uncleared = Vec::new();
    for earlier in earlier_homes(&folder, home) {
        if !retired(cx, Some(executable), &earlier, &folder, printed).await {
            uncleared.push(earlier);
        }
    }
    let wanted = Wanted::read(cx, mcp_url)?;
    let mut stamp = Stamp {
        home: home.clone(),
        uncleared,
        digest: None,
    };
    wanted.write(&folder, &stamp)?;
    if !in_codex {
        let path = folder
            .to_str()
            .ok_or("ReviewQ's data directory path is not UTF-8.")?;
        codex.must(&["plugin", "marketplace", "add", path]).await?;
    }
    codex.must(&["plugin", "add", PLUGIN, "--json"]).await?;
    let listed = matches!(codex.marketplace(&folder).await?, Listing::Ours);
    let confirmed = codex
        .plugin()
        .await?
        .is_some_and(|plugin| plugin.serves(&wanted, &folder));
    if !listed || !confirmed {
        return Err("Codex could not confirm the installed ReviewQ plugin and version.".into());
    }
    stamp.digest = Some(wanted.digest);
    stamp.write(&folder)?;
    Ok(Installed::Done)
}

/// Installs the plugin again when the release, the service's MCP address or the Codex home
/// changed since it was last installed, as after an update of ReviewQ or a new port, or when
/// Codex no longer has it, as after a reset of the Codex home or a `codex plugin remove`. Run
/// by the installed service after it started; it looks first without the installation lock.
/// It only logs what fails.
pub(super) async fn repair_after_start(
    cx: InstallContext,
    executable: PathBuf,
    mcp_url: String,
    lock: &dyn InstallLock,
) {
    let folder = real_folder(&cx);
    let codex = Codex {
        executable: &executable,
        cx: &cx,
        home: &cx.agent_home,
    };
    let mut printed = Vec::new();
    let repaired = async {
        let wanted = Wanted::read(&cx, &mcp_url)?;
        let recorded = wanted.installed(&folder);
        // Codex is asked once, since its home can lose the plugin without ReviewQ's record
        // knowing. A list that fails leaves the answer to the install, which names it.
        if recorded
            && let Ok(Some(plugin)) = codex.plugin().await
            && plugin.serves(&wanted, &folder)
        {
            return Ok(());
        }
        let Some(_lock) = lock.lock_after_start().await? else {
            return Ok(());
        };
        // An install that held the lock may have finished what this start found undone.
        if !recorded && Wanted::read(&cx, &mcp_url)?.installed(&folder) {
            return Ok(());
        }
        let installed = install(&cx, &executable, &mcp_url, &mut printed).await;
        if let Installed::Unsupported = installed? {
            printed.push((
                Stream::Err,
                "This Codex has no plugin commands, so ReviewQ's tools are not in Codex. Update Codex and restart ReviewQ.".to_owned(),
            ));
        }
        Ok::<_, InstallFailure>(())
    };
    let repaired = repaired.await;
    for (_, line) in printed {
        eprintln!("{line}");
    }
    if let Err(error) = repaired {
        eprintln!(
            "ReviewQ could not repair its Codex plugin. {}",
            with_full_stop(&error.to_string())
        );
    }
}

/// Removes the plugin and ReviewQ's marketplace from the Codex home and from the earlier ones
/// the folder records, then the assembled folder. `executable` is `None` when Codex cannot be
/// found. When Codex cannot be asked, or refuses, the uninstall goes on: the folder still goes,
/// and one line says what failed or gives the commands that remove what may remain in Codex;
/// the next install replaces a record left that way.
pub(super) async fn remove(
    cx: &InstallContext,
    executable: Option<&Path>,
    printed: &mut Vec<(Stream, String)>,
) -> Result<(), InstallFailure> {
    let folder = real_folder(cx);
    let earlier = earlier_homes(&folder, &cx.agent_home);
    for home in std::iter::once(&cx.agent_home).chain(&earlier) {
        retired(cx, executable, home, &folder, printed).await;
    }
    if exists(&folder)? {
        fs::remove_dir_all(&folder)?;
        sync(&cx.data_dir)?;
    }
    Ok(())
}

/// Runs `retire` for a caller that goes on without it, saying what failed. Returns whether
/// Codex was asked and did it.
async fn retired(
    cx: &InstallContext,
    executable: Option<&Path>,
    home: &Path,
    folder: &Path,
    printed: &mut Vec<(Stream, String)>,
) -> bool {
    retire(cx, executable, home, folder, printed)
        .await
        .unwrap_or_else(|error| {
            printed.push((
                Stream::Err,
                format!(
                    "ReviewQ could not remove its Codex plugin from {}. {}",
                    home.display(),
                    with_full_stop(&error.to_string())
                ),
            ));
            false
        })
}

/// Takes ReviewQ's plugin and its marketplace in `folder` out of the Codex home `home`. A
/// marketplace by ReviewQ's name from another folder, and its plugin, are not ReviewQ's and
/// stay. Returns whether Codex could be asked; when it cannot while the folder is there, one
/// line says what to remove.
async fn retire(
    cx: &InstallContext,
    executable: Option<&Path>,
    home: &Path,
    folder: &Path,
    printed: &mut Vec<(Stream, String)>,
) -> Result<bool, InstallFailure> {
    let codex = executable.map(|executable| Codex {
        executable,
        cx,
        home,
    });
    let listing = match &codex {
        Some(codex) => codex.marketplace(folder).await,
        None => Ok(Listing::Unsupported),
    };
    let mut asked = true;
    match (&codex, listing) {
        (Some(codex), Ok(Listing::Broken | Listing::Ours)) => codex.forget().await?,
        // Without a marketplace of ReviewQ's name, only a plugin can be left, and no other
        // marketplace can own one by its ID. Codex's removal reads only its own disk and
        // succeeds when there is nothing to remove, so it is run instead of asking Codex's
        // full list first, which can wait on remote marketplaces.
        (Some(codex), Ok(Listing::Absent)) => {
            codex.must(&["plugin", "remove", PLUGIN]).await?;
        }
        (_, Ok(Listing::Other(_))) => {}
        (_, listing) if exists(folder)? => {
            asked = false;
            let reason = listing
                .err()
                // The reason sits inside the sentence, so its own full stop is dropped.
                .map(|error| format!(" ({})", error.to_string().trim_end_matches('.')))
                .unwrap_or_default();
            printed.push((
                Stream::Err,
                format!(
                    "ReviewQ could not ask Codex to remove its {PLUGIN} plugin from {}{reason}. Remove it and the {MARKETPLACE} marketplace there with `codex plugin remove {PLUGIN}` and `codex plugin marketplace remove {MARKETPLACE}`.",
                    home.display()
                ),
            ));
        }
        _ => {}
    }
    Ok(asked)
}
