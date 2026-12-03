//! `reviewq internal build-release`: a release folder written from the running program, a built
//! web folder and the files compiled into the program, with its manifest, checked as an install
//! checks it before it takes its place.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use data_encoding::HEXLOWER;
use regex::Regex;
use reviewq_agents::{AGENT_PROVIDERS, release_files};
use reviewq_core::providers::agents::installer::ReleaseContext;
use reviewq_core::providers::tool_names;
use reviewq_daemon::http::{INSTALLED_OFF, PROVIDER_LISTS_ELEMENT};
use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
use reviewq_platform::desktop::windows::ICON;
use reviewq_protocol::tools::ToolNames;
use reviewq_utils::hash::sha256_reader;

use super::Failure;
use super::agents::failed;
use super::bundle::{Bundle, Entry, FIXED, Manifest, hash_string, target};

/// The service unit's template, which the installer fills for the user.
const UNIT: &[u8] = include_bytes!("../../assets/reviewq.service.in");
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// What a file or folder name in a release may hold.
const NAME: &str = "^[A-Za-z0-9._@+-]+$";

/// Writes the release of the commit `source` into `reviewq-{version}-{target}` under `parent`,
/// `target/package` when none is given, from this program and the web files under `web`, and
/// prints the folder and its manifest's SHA-256. An identical release already there is kept;
/// another is refused.
pub(crate) async fn build_release(
    web: &Path,
    source: &str,
    parent: Option<&Path>,
) -> Result<(), Failure> {
    if !hash_string(source, 40) {
        return Err("The source must be a full commit ID in lowercase.".into());
    }
    let requested = parent.unwrap_or(Path::new("target/package"));
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(requested)?;
    if requested.symlink_metadata()?.file_type().is_symlink() {
        return Err("Package output is a symlink.".into());
    }
    // The bundle check takes only a canonical path, and a build driver may link the folder.
    let output = requested.canonicalize()?;
    let directory = output.join(format!("reviewq-{VERSION}-{}", target()));
    let stage = tempfile::Builder::new()
        .prefix(".reviewq-package.")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(&output)?;
    let root = stage.path();
    put(
        root,
        "bin/reviewq",
        0o700,
        &mut File::open(std::env::current_exe()?)?,
    )?;
    let names = Regex::new(NAME)?;
    for path in files(web, "", &names)? {
        put(
            root,
            &format!("web/{path}"),
            0o600,
            &mut File::open(web.join(&path))?,
        )?;
    }
    check_web(&root.join("web"), &names)?;
    let tools = release_names()?;
    for file in release_files(&ReleaseContext {
        version: VERSION,
        tools: &tools,
    }) {
        put(root, file.path, 0o600, &mut &*file.contents)?;
    }
    put(root, "packaging/reviewq.service.in", 0o600, &mut &*UNIT)?;
    put(root, "packaging/notification.png", 0o600, &mut &*ICON)?;
    let mut entries = Vec::new();
    for path in files(root, "", &names)? {
        let file = root.join(&path);
        let info = file.symlink_metadata()?;
        entries.push(Entry {
            path,
            mode: info.permissions().mode() & 0o777,
            size: info.len(),
            sha256: HEXLOWER.encode(&sha256_reader(&mut File::open(&file)?)?),
        });
    }
    let mut manifest = serde_json::to_vec(&Manifest::new(
        VERSION.to_owned(),
        source.to_owned(),
        entries,
    ))?;
    manifest.push(b'\n');
    put(root, "manifest.json", 0o600, &mut &*manifest)?;
    for agent in AGENT_PROVIDERS {
        agent.installer.release_check(root).await.map_err(failed)?;
    }
    Bundle::read(root)?;
    match directory.symlink_metadata() {
        Ok(found) => {
            if found.file_type().is_symlink()
                || fs::read(directory.join("manifest.json")).ok().as_ref() != Some(&manifest)
            {
                return Err(format!(
                    "A different release already exists at {}.",
                    directory.display()
                )
                .into());
            }
            Bundle::read(&directory)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::rename(root, &directory)?;
        }
        Err(error) => return Err(error.into()),
    }
    println!(
        "{}\nBundle SHA-256 {}",
        directory.display(),
        HEXLOWER.encode(&reviewq_utils::hash::sha256(&manifest))
    );
    Ok(())
}

/// The paths of every agent's files in a release.
pub(super) fn release_paths() -> Result<Vec<&'static str>, Failure> {
    let tools = release_names()?;
    Ok(release_files(&ReleaseContext {
        version: VERSION,
        tools: &tools,
    })
    .into_iter()
    .map(|file| file.path)
    .collect())
}

/// The provider names a release's agent files are written with: those of the providers this
/// program is built with, as the service names them.
fn release_names() -> Result<ToolNames, Failure> {
    Ok(tool_names(
        AGENT_PROVIDERS.iter().map(|agent| agent.descriptor),
        GIT_HOSTING_PROVIDERS
            .iter()
            .map(|provider| provider.descriptor),
        ISSUE_TRACKER_PROVIDERS
            .iter()
            .map(|provider| provider.descriptor),
    )?)
}

/// Writes `from` into a new file at `path` under `root` with `mode`, with any missing folder
/// above it private to the user.
fn put(root: &Path, path: &str, mode: u32, from: &mut impl io::Read) -> Result<(), Failure> {
    let file = root.join(path);
    if let Some(parent) = file.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let mut written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&file)?;
    io::copy(from, &mut written)?;
    written.flush()?;
    written.set_permissions(Permissions::from_mode(mode))?;
    Ok(())
}

/// Every file under `prefix` in `root`, in name order, as paths below `root`. A name a release
/// cannot hold, or an entry that is neither a folder nor a regular file, is refused.
fn files(root: &Path, prefix: &str, names: &Regex) -> Result<Vec<String>, Failure> {
    let mut listed: Vec<_> = fs::read_dir(root.join(prefix))?
        .map(|entry| Ok(entry?.file_name()))
        .collect::<io::Result<_>>()?;
    listed.sort();
    let mut inventory = Vec::new();
    for name in listed {
        let name = name
            .to_str()
            .filter(|name| names.is_match(name))
            .ok_or_else(|| format!("Unsupported package filename {}.", name.to_string_lossy()))?;
        let relative = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let kind = root.join(&relative).symlink_metadata()?.file_type();
        if kind.is_dir() {
            inventory.extend(files(root, &relative, names)?);
        } else if kind.is_file() {
            inventory.push(relative);
        } else {
            return Err(format!("Expected a regular package file at {relative}.").into());
        }
    }
    Ok(inventory)
}

/// The staged web folder serves the dashboard: each page's module entry and every file a page
/// names at the root, the pages a release must hold, the stopped page's one marker the service
/// swaps, and every script a script loads from beside it.
fn check_web(web: &Path, names: &Regex) -> Result<(), Failure> {
    let inventory: BTreeSet<String> = files(web, "", names)?.into_iter().collect();
    let module = Regex::new(r#"<script(?-u:\b)[^>]*type="module""#)?;
    let reference = Regex::new(r#"(?-u:\b)(?:src|href)="(/[^"]+)""#)?;
    let lazy = Regex::new(
        r#"(?:import\((?-u:\s)*|from(?-u:\s)*)["']\./([A-Za-z0-9_@.+-]+\.(?:js|css))["']"#,
    )?;
    for entry in ["index.html", "diagram-producer.html"] {
        let page = fs::read_to_string(web.join(entry))?;
        if !module.is_match(&page) {
            return Err(format!("Missing production module entry {entry}.").into());
        }
        for found in reference.captures_iter(&page) {
            let named = &found[1];
            let path = named[1..].split(['?', '#']).next().unwrap_or_default();
            if !inventory.contains(path) {
                return Err(format!("Missing web entry reference {named}.").into());
            }
        }
    }
    for entry in FIXED.iter().filter_map(|path| path.strip_prefix("web/")) {
        if !inventory.contains(entry) {
            return Err(format!("Missing web file {entry}.").into());
        }
    }
    // The service swaps this one literal to show the stopped page's Start button.
    if fs::read_to_string(web.join("stopped.html"))?
        .matches(INSTALLED_OFF)
        .count()
        != 1
    {
        return Err(r#"stopped.html must contain data-installed="off" exactly once."#.into());
    }
    // The service fills this one element with the provider lists, and serves the page without
    // them when it finds none or more than one.
    if fs::read_to_string(web.join("index.html"))?
        .matches(PROVIDER_LISTS_ELEMENT)
        .count()
        != 1
    {
        return Err(
            "index.html must contain the empty provider-lists element exactly once.".into(),
        );
    }
    for path in inventory.iter().filter(|path| path.ends_with(".js")) {
        let code = fs::read_to_string(web.join(path))?;
        let folder = &path[..path.rfind('/').map_or(0, |end| end + 1)];
        for found in lazy.captures_iter(&code) {
            let nearby = format!("{folder}{}", &found[1]);
            if !inventory.contains(&nearby) {
                return Err(format!("Missing lazy web asset {nearby}.").into());
            }
        }
    }
    Ok(())
}
