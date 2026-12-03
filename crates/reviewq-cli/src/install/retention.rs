use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use data_encoding::HEXLOWER;
use reviewq_core::providers::agents::installer::files::{
    REGULAR, conflict, ensure_dir, exists, parent, private, read_json_with_limit, refused_file,
    sync, write_json,
};
use reviewq_utils::fs::open_regular;
use reviewq_utils::hash::sha256_reader;
use serde::{Deserialize, Serialize};

use super::bundle::{self, Bundle, Entry};
use super::folders::Folders;
use super::journal::Release;
use super::{Failure, files};

pub(crate) const PREVIOUS_ASSETS: &str = "previous-assets";
const JOURNAL: &str = "release-retention.json";
const JOURNAL_LIMIT: u64 = 8 * 1024 * 1024;
const RETIRE_PREFIX: &str = ".retire-";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WebAssets {
    release: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StagedWeb {
    assets: WebAssets,
    staging: String,
    source: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    retained: Option<WebAssets>,
    planned: Option<StagedWeb>,
    retirement: Option<String>,
}

impl Journal {
    fn load(paths: &Folders) -> Result<Self, Failure> {
        let path = paths.state.join(JOURNAL);
        let journal = read_json_with_limit::<Self>(&path, JOURNAL_LIMIT)?.unwrap_or_default();
        if journal
            .planned
            .as_ref()
            .and_then(|plan| plan.source.as_ref())
            .is_some_and(|id| !bundle::hash_string(id, 64))
        {
            return Err(conflict(&path));
        }
        for record in journal
            .retained
            .iter()
            .chain(journal.planned.iter().map(|plan| &plan.assets))
        {
            if !bundle::hash_string(&record.release, 64) {
                return Err(conflict(&path));
            }
            for entry in &record.entries {
                asset_name(entry)?;
            }
        }
        Ok(journal)
    }

    fn save(&self, paths: &Folders) -> Result<(), Failure> {
        let path = paths.state.join(JOURNAL);
        if self.retained.is_none() && self.planned.is_none() && self.retirement.is_none() {
            return remove_file(&path);
        }
        write_json(&path, self)
    }

    fn quarantine<'a>(
        &mut self,
        paths: &Folders,
        bundles: impl IntoIterator<Item = &'a Bundle>,
        conflicts: &mut Vec<PathBuf>,
    ) -> Result<(), Failure> {
        let mut bundles = bundles.into_iter().peekable();
        if bundles.peek().is_none() {
            return Ok(());
        }
        let operation = files::reserve_operation(paths, RETIRE_PREFIX)?;
        let stage = files::operation_path(paths, RETIRE_PREFIX, &operation)?;
        self.retirement = Some(operation);
        self.save(paths)?;
        ensure_dir(&stage, true)?;
        for bundle in bundles {
            if ensure_dir(&bundle.root, true).is_ok() && bundle.verify().is_ok() {
                files::quarantine(&stage, &bundle.id, &bundle.root)?;
            } else {
                conflicts.push(bundle.root.clone());
            }
        }
        self.finish_retirement(paths)
    }

    fn finish_retirement(&mut self, paths: &Folders) -> Result<(), Failure> {
        if let Some(operation) = self.retirement.take() {
            let stage = files::operation_path(paths, RETIRE_PREFIX, &operation)?;
            if exists(&stage)? {
                ensure_dir(&stage, true)?;
                fs::remove_dir_all(&stage)?;
                sync(parent(&stage)?)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Plan {
    journal: Journal,
}

impl Plan {
    pub(super) fn prepare(
        paths: &Folders,
        old: Option<&Release>,
        next: &Bundle,
        staging: &str,
    ) -> Result<Self, Failure> {
        let mut journal = Journal::load(paths)?;
        journal.finish_retirement(paths)?;
        if journal
            .planned
            .as_ref()
            .is_some_and(|plan| plan.staging == staging && plan.assets.release == next.id)
        {
            return Ok(Self { journal });
        }
        if journal
            .planned
            .as_ref()
            .is_some_and(|record| old.is_some_and(|release| record.assets.release == release.id))
        {
            journal.retained = journal.planned.take().map(|plan| plan.assets);
        }
        let before = old.and_then(|release| installed_bundle(paths, &release.id).ok());
        let (entries, source) = match before {
            // The same web files: the retained record of the previous release carries over.
            Some(previous) if web_files(&previous).eq(web_files(next)) => journal
                .retained
                .as_ref()
                .filter(|record| record.release == previous.id)
                .map_or_else(
                    || (Vec::new(), None),
                    |record| (record.entries.clone(), None),
                ),
            Some(previous) => previous_assets(previous, next)?,
            None => (Vec::new(), None),
        };
        journal.planned = Some(StagedWeb {
            assets: WebAssets {
                release: next.id.clone(),
                entries,
            },
            staging: staging.to_owned(),
            source,
        });
        let plan = Self { journal };
        plan.preflight(paths)?;
        Ok(plan)
    }

    fn preflight(&self, paths: &Folders) -> Result<(), Failure> {
        let planned = self
            .journal
            .planned
            .as_ref()
            .ok_or("Missing retained web plan.")?;
        let root = paths.data_dir.join(PREVIOUS_ASSETS);
        if !planned.assets.entries.is_empty() && exists(&root)? {
            ensure_dir(&root, true)?;
        }
        for entry in &planned.assets.entries {
            let path = root.join(asset_name(entry)?);
            if exists(&path)? {
                if !matches_asset(&path, &[entry]) {
                    return Err(conflict(&path));
                }
            } else if let Some(source) = &planned.source {
                let source = release_path(paths, source).join(&entry.path);
                if !matches_asset(&source, &[entry]) {
                    return Err(conflict(&source));
                }
            }
        }
        Ok(())
    }

    pub(super) fn record(&self, paths: &Folders) -> Result<(), Failure> {
        self.journal.save(paths)
    }

    pub(super) fn publish(&self, paths: &Folders, stage: &Path) -> Result<(), Failure> {
        let root = paths.data_dir.join(PREVIOUS_ASSETS);
        let planned = self
            .journal
            .planned
            .as_ref()
            .ok_or("Missing retained web plan.")?;
        for entry in &planned.assets.entries {
            let path = root.join(asset_name(entry)?);
            if exists(&path)? {
                if !matches_asset(&path, &[entry]) {
                    return Err(conflict(&path));
                }
                continue;
            }
            let Some(source) = &planned.source else {
                // A pre-upgrade tab can reload if its retained file was removed.
                continue;
            };
            ensure_dir(parent(&path)?, true)?;
            let staged = stage.join("asset");
            let source = release_path(paths, source).join(&entry.path);
            if !matches_asset(&source, &[entry]) {
                return Err(conflict(&source));
            }
            files::copy(&source, &staged, entry.mode)?;
            if !matches_asset(&staged, &[entry]) {
                return Err(conflict(&source));
            }
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &staged,
                rustix::fs::CWD,
                &path,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
            sync(parent(&path)?)?;
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        paths: &Folders,
        active: &Release,
        known: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>, Failure> {
        files::verify_current(paths, active)?;
        let (bundles, mut conflicts) = known_bundles(paths, known)?;
        let planned = self
            .journal
            .planned
            .take()
            .ok_or("Missing retained web plan.")?
            .assets;
        let keep = planned
            .entries
            .iter()
            .map(asset_name)
            .collect::<Result<BTreeSet<_>, _>>()?;
        prune_assets(
            &paths.data_dir.join(PREVIOUS_ASSETS),
            &bundles,
            self.journal.retained.as_ref(),
            &keep,
            &mut conflicts,
        )?;
        // Record the retained web files before their source bundle can be retired.
        self.journal.retained = (!keep.is_empty()).then_some(planned);
        self.journal.quarantine(
            paths,
            bundles.iter().filter(|bundle| bundle.id != active.id),
            &mut conflicts,
        )?;
        self.journal.save(paths)?;
        known.retain(|id| id == &active.id || conflicts.contains(&release_path(paths, id)));
        conflicts.sort_unstable();
        conflicts.dedup();
        Ok(conflicts)
    }

    pub(super) fn restore(
        mut self,
        paths: &Folders,
        active: &Release,
        failed: &Release,
        known: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>, Failure> {
        files::verify_current(paths, active)?;
        let mut conflicts = Vec::new();
        let keep = self
            .journal
            .retained
            .iter()
            .flat_map(|record| &record.entries)
            .map(asset_name)
            .collect::<Result<BTreeSet<_>, _>>()?;
        let planned = self.journal.planned.take().map(|plan| plan.assets);
        prune_assets(
            &paths.data_dir.join(PREVIOUS_ASSETS),
            &[],
            planned.as_ref(),
            &keep,
            &mut conflicts,
        )?;
        if failed.id != active.id {
            let directory = release_path(paths, &failed.id);
            if exists(&directory)? {
                match installed_bundle(paths, &failed.id) {
                    Ok(bundle) => self.journal.quarantine(paths, [&bundle], &mut conflicts)?,
                    Err(_) => conflicts.push(directory.clone()),
                }
            }
            if !conflicts.contains(&directory) {
                known.retain(|id| id != &failed.id);
            }
        }
        self.journal.save(paths)?;
        Ok(conflicts)
    }
}

pub(super) fn remove_assets(paths: &Folders, known: &[String]) -> Result<Vec<PathBuf>, Failure> {
    let mut journal = Journal::load(paths)?;
    journal.finish_retirement(paths)?;
    journal.save(paths)?;
    let (bundles, mut conflicts) = known_bundles(paths, known)?;
    let keep = BTreeSet::new();
    prune_assets(
        &paths.data_dir.join(PREVIOUS_ASSETS),
        &bundles,
        journal.retained.as_ref(),
        &keep,
        &mut conflicts,
    )?;
    Ok(conflicts)
}

pub(super) fn clear_assets_journal(paths: &Folders) -> Result<(), Failure> {
    remove_file(&paths.state.join(JOURNAL))
}

fn previous_assets(
    previous: Bundle,
    next: &Bundle,
) -> Result<(Vec<Entry>, Option<String>), Failure> {
    let active: BTreeMap<_, _> = next.assets().collect();
    let mut entries = Vec::new();
    for (name, entry) in previous.assets() {
        if !fingerprinted(name) {
            continue;
        }
        if let Some(new) = active.get(name) {
            if *new != entry {
                return Err(
                    format!("Different web assets share the fingerprinted path {name}.").into(),
                );
            }
        } else {
            entries.push(entry.clone());
        }
    }
    Ok((entries, Some(previous.id)))
}

fn asset_name(entry: &Entry) -> Result<&str, Failure> {
    entry
        .path
        .strip_prefix("web/assets/")
        .filter(|name| bundle::relative(name))
        .ok_or_else(|| "Invalid retained web asset path.".into())
}

fn fingerprinted(name: &str) -> bool {
    let Some((stem, _)) = name.rsplit_once('.') else {
        return false;
    };
    match stem.as_bytes().last_chunk::<9>() {
        Some([b'-', hash @ ..]) => hash
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(byte)),
        _ => false,
    }
}

fn web_files(bundle: &Bundle) -> impl Iterator<Item = &Entry> {
    bundle
        .manifest
        .files
        .iter()
        .filter(|entry| entry.path.starts_with("web/"))
}

fn release_path(paths: &Folders, id: &str) -> PathBuf {
    paths.data_dir.join("releases").join(id)
}

fn installed_bundle(paths: &Folders, id: &str) -> Result<Bundle, Failure> {
    if !bundle::hash_string(id, 64) {
        return Err("Invalid known release identity.".into());
    }
    let directory = release_path(paths, id);
    let bundle = Bundle::inventory(&directory)?;
    if bundle.id == id {
        Ok(bundle)
    } else {
        Err(conflict(&directory))
    }
}

fn known_bundles(
    paths: &Folders,
    known: &[String],
) -> Result<(Vec<Bundle>, Vec<PathBuf>), Failure> {
    let mut bundles = Vec::new();
    let mut conflicts = Vec::new();
    for id in known {
        if !bundle::hash_string(id, 64) {
            return Err("Invalid known release identity.".into());
        }
        let directory = release_path(paths, id);
        if exists(&directory)? {
            match installed_bundle(paths, id) {
                Ok(bundle) => bundles.push(bundle),
                Err(_) => conflicts.push(directory),
            }
        }
    }
    Ok((bundles, conflicts))
}

fn prune_assets(
    root: &Path,
    bundles: &[Bundle],
    retained: Option<&WebAssets>,
    keep: &BTreeSet<&str>,
    conflicts: &mut Vec<PathBuf>,
) -> Result<(), Failure> {
    if !exists(root)? {
        return Ok(());
    }
    if ensure_dir(root, true).is_err() {
        conflicts.push(root.to_path_buf());
        return Ok(());
    }
    let mut owned: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for (name, entry) in bundles.iter().flat_map(Bundle::assets) {
        owned.entry(name).or_default().push(entry);
    }
    if let Some(record) = retained {
        for entry in &record.entries {
            owned.entry(asset_name(entry)?).or_default().push(entry);
        }
    }
    let mut directories = BTreeSet::new();
    for (name, entries) in owned {
        if keep.contains(name) {
            continue;
        }
        let path = root.join(name);
        let directory = parent(&path)?;
        if exists(directory)? {
            if ensure_dir(directory, true).is_err() {
                conflicts.push(directory.to_path_buf());
                continue;
            }
            if exists(&path)? {
                if !matches_asset(&path, &entries) {
                    conflicts.push(path);
                    continue;
                }
                remove_file(&path)?;
            }
            for ancestor in directory.ancestors().take_while(|path| *path != root) {
                directories.insert(ancestor.to_path_buf());
            }
        }
    }
    for directory in directories.iter().rev().map(PathBuf::as_path).chain([root]) {
        match fs::remove_dir(directory) {
            Ok(()) => sync(parent(directory)?)?,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn matches_asset(path: &Path, entries: &[&Entry]) -> bool {
    let check = || -> Result<bool, Failure> {
        // Reject symlinked parents as well as symlinks and hard links at the file.
        if path.canonicalize()? != path {
            return Ok(false);
        }
        let (mut file, _) = open_regular(path, &REGULAR).map_err(refused_file(path))?;
        private(&file, path)?;
        let size = file.metadata()?.len();
        let digest = HEXLOWER.encode(&sha256_reader(&mut file)?);
        Ok(entries
            .iter()
            .any(|entry| entry.size == size && entry.sha256 == digest))
    };
    check().unwrap_or(false)
}

fn remove_file(path: &Path) -> Result<(), Failure> {
    if exists(path)? {
        fs::remove_file(path)?;
        sync(parent(path)?)?;
    }
    Ok(())
}
