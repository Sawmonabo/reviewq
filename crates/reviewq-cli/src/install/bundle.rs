use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use data_encoding::HEXLOWER;
use reviewq_core::providers::agents::installer::files::{REGULAR, refused_file};
use reviewq_utils::fs::open_regular;
use reviewq_utils::hash::sha256_reader;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Failure;

const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 16_384;
/// The release's own files every release holds; each agent's files follow them.
pub(super) const FIXED: &[&str] = &[
    "bin/reviewq",
    "web/index.html",
    "web/icon.svg",
    "web/diagram-producer.html",
    "web/stopped.html",
    "web/worker.js",
    "web/manifest.webmanifest",
    "packaging/reviewq.service.in",
    "packaging/notification.png",
];
/// The store format a release's service reads, which its manifest names.
pub(super) const STORE: i64 = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    format: u32,
    pub version: String,
    target: String,
    source: String,
    protocol: u32,
    pub store: i64,
    pub files: Vec<Entry>,
}

impl Manifest {
    /// The manifest of a release built from `source`, its files sorted by path.
    pub(super) fn new(version: String, source: String, mut files: Vec<Entry>) -> Self {
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Self {
            format: 1,
            version,
            target: target(),
            source,
            protocol: 1,
            store: STORE,
            files,
        }
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub path: String,
    pub mode: u32,
    pub size: u64,
    pub sha256: String,
}

pub(crate) struct Bundle {
    pub id: String,
    pub root: PathBuf,
    pub manifest: Manifest,
}

impl Bundle {
    pub(crate) fn read(path: &Path) -> Result<Self, Failure> {
        let bundle = Self::inventory(path)?;
        bundle.verify_supported()?;
        bundle.verify()?;
        Ok(bundle)
    }

    pub(super) fn inventory(path: &Path) -> Result<Self, Failure> {
        if !path.is_absolute() || !path.symlink_metadata()?.is_dir() || path.canonicalize()? != path
        {
            return Err("Use the canonical absolute directory of the release bundle.".into());
        }
        let mut bytes = Vec::new();
        let manifest_path = path.join("manifest.json");
        open_regular(&manifest_path, &REGULAR)
            .map_err(refused_file(&manifest_path))?
            .0
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err("Release manifest exceeds 4 MiB.".into());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        let mut canonical = serde_json::to_vec(&manifest)?;
        canonical.push(b'\n');
        if canonical != bytes || manifest.format != 1 || manifest.files.len() > MAX_FILES {
            return Err("Noncanonical or unsupported release manifest.".into());
        }
        let mut previous = "";
        for entry in &manifest.files {
            if previous >= entry.path.as_str()
                || !relative(&entry.path)
                || !hash_string(&entry.sha256, 64)
                || entry.mode > 0o777
            {
                return Err(format!("Invalid release entry {}", entry.path).into());
            }
            previous = &entry.path;
        }
        Ok(Self {
            id: HEXLOWER.encode(&Sha256::digest(&bytes)),
            root: path.to_path_buf(),
            manifest,
        })
    }

    fn verify_supported(&self) -> Result<(), Failure> {
        let manifest = &self.manifest;
        if manifest.protocol != 1
            || manifest.store != STORE
            || manifest.target != target()
            || !path_token(&manifest.version)
            || !hash_string(&manifest.source, 40)
        {
            return Err("Noncanonical or unsupported release manifest.".into());
        }
        for entry in &manifest.files {
            if !allowed(&entry.path)
                || entry.mode
                    != if entry.path == "bin/reviewq" {
                        0o700
                    } else {
                        0o600
                    }
            {
                return Err(format!("Invalid release entry {}", entry.path).into());
            }
        }
        if required_files()?.any(|path| {
            manifest
                .files
                .binary_search_by_key(&&*path, |entry| entry.path.as_str())
                .is_err()
        }) {
            return Err("A required release component is missing.".into());
        }
        Ok(())
    }

    pub(super) fn verify(&self) -> Result<(), Failure> {
        let mut actual = BTreeSet::new();
        walk(&self.root, &self.root, &mut actual)?;
        let mut expected = BTreeSet::from(["manifest.json".to_owned()]);
        for entry in &self.manifest.files {
            let path = self.root.join(&entry.path);
            let (mut file, info) = open_regular(&path, &REGULAR).map_err(refused_file(&path))?;
            if info.len() != entry.size
                || info.permissions().mode() & 0o777 != entry.mode
                || HEXLOWER.encode(&sha256_reader(&mut file)?) != entry.sha256
            {
                return Err(format!("Release contents changed at {}", entry.path).into());
            }
            expected.insert(entry.path.clone());
        }
        if expected != actual {
            return Err("Release inventory differs from the files on disk.".into());
        }
        Ok(())
    }

    pub(super) fn assets(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.manifest
            .files
            .iter()
            .filter_map(|entry| Some((entry.path.strip_prefix("web/assets/")?, entry)))
    }
}

/// Every file a release must hold: its own, then each agent's at the paths it gives.
pub(super) fn required_files() -> Result<impl Iterator<Item = Cow<'static, str>>, Failure> {
    let agents = super::build::release_paths()?;
    Ok(FIXED
        .iter()
        .map(|path| Cow::Borrowed(*path))
        .chain(agents.into_iter().map(Cow::Borrowed)))
}

/// The platform a release runs on, as its manifest names it.
pub(super) fn target() -> String {
    format!("{}-unknown-linux-{}", std::env::consts::ARCH, target_env())
}

fn walk(root: &Path, directory: &Path, output: &mut BTreeSet<String>) -> Result<(), Failure> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let name = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("Non-UTF-8 bundle path.")?;
        if !relative(name) {
            return Err(format!("Unsupported release path {name}").into());
        }
        match entry.file_type()? {
            kind if kind.is_dir() => {
                let before = output.len();
                walk(root, &path, output)?;
                if output.len() == before {
                    return Err(format!("Empty release directory {name}").into());
                }
            }
            kind if kind.is_file() => {
                output.insert(name.to_owned());
                if output.len() > MAX_FILES + 1 {
                    return Err("Release directory contains too many files.".into());
                }
            }
            _ => return Err(format!("Nonregular release entry {name}").into()),
        }
    }
    Ok(())
}

pub(super) fn relative(value: &str) -> bool {
    value.len() <= 1024
        && value
            .split('/')
            .all(|part| path_token(part) && part != "." && part != "..")
        && Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn path_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._@+-".contains(&c))
}

fn allowed(path: &str) -> bool {
    path == "bin/reviewq"
        || matches!(
            path,
            "packaging/reviewq.service.in" | "packaging/notification.png"
        )
        || ["web/", "hosts/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

pub(super) fn hash_string(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

const fn target_env() -> &'static str {
    if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    }
}
