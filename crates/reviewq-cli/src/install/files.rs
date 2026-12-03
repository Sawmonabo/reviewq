use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use data_encoding::HEXLOWER;
use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::installer::files::{
    REGULAR, conflict, ensure_dir, exists, parent, private, refused_file, sync, write_json,
};
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_platform::wsl;
use reviewq_utils::fs::{open_regular, write_atomic};
use sha2::{Digest, Sha256};

use super::bundle::Bundle;
use super::folders::{self, Folders};
use super::journal::Release;
use super::{Failure, retention};

pub(super) fn unit_digest(path: &Path) -> Result<Option<String>, Failure> {
    Ok(read_unit(path)?.map(|bytes| HEXLOWER.encode(&Sha256::digest(bytes))))
}

pub(super) fn read_unit(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    const LIMIT: u64 = 16 * 1024;
    if !exists(path)? {
        return Ok(None);
    }
    let (file, _) = open_regular(path, &REGULAR).map_err(|_| conflict(path))?;
    private(&file, path)?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(conflict(path));
    }
    Ok(Some(bytes))
}

pub(super) fn verify_current(paths: &Folders, release: &Release) -> Result<(), Failure> {
    let pointer = current(paths);
    if fs::read_link(&pointer).ok().as_ref() != Some(&release_target(release)) {
        return Err(conflict(&pointer));
    }
    Ok(())
}

pub(super) fn preflight(
    paths: &Folders,
    old: Option<&Release>,
    next: Option<&Release>,
) -> Result<(), Failure> {
    let wanted = [old, next];
    allowed_link(
        &current(paths),
        wanted.into_iter().flatten().map(release_target),
    )?;
    allowed_link(
        &paths.launcher,
        wanted.into_iter().flatten().map(|_| launcher_target(paths)),
    )?;
    if let Some(existing) = unit_digest(&paths.unit)?
        && !wanted
            .into_iter()
            .flatten()
            .any(|release| release.unit == existing)
    {
        return Err(conflict(&paths.unit));
    }
    for agent in AGENT_PROVIDERS {
        let links = wanted
            .into_iter()
            .flatten()
            .filter_map(|release| agent_link(paths, agent, release))
            .collect::<Vec<_>>();
        for (path, _) in &links {
            allowed_link(
                path,
                links
                    .iter()
                    .filter(|(other, _)| other == path)
                    .map(|(_, target)| target.clone()),
            )?;
        }
    }
    Ok(())
}

/// Refuses an agent's link that `next` adds where something already is.
pub(super) fn check_new_links(
    paths: &Folders,
    old: Option<&Release>,
    next: &Release,
) -> Result<(), Failure> {
    for agent in AGENT_PROVIDERS {
        if let Some((path, _)) = agent_link(paths, agent, next)
            && old
                .and_then(|release| agent_link(paths, agent, release))
                .map(|(old, _)| old)
                .as_ref()
                != Some(&path)
            && exists(&path)?
        {
            return Err(conflict(&path));
        }
    }
    Ok(())
}

pub(super) fn reserve_stage(paths: &Folders) -> Result<String, Failure> {
    reserve_operation(paths, ".stage-")
}

pub(super) fn reserve_removal(paths: &Folders) -> Result<String, Failure> {
    reserve_operation(paths, ".remove-")
}

pub(super) fn reserve_operation(paths: &Folders, prefix: &str) -> Result<String, Failure> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| "Could not reserve release staging.")?;
    let id = HEXLOWER.encode(&random);
    let path = operation_path(paths, prefix, &id)?;
    if exists(&path)? {
        return Err(conflict(&path));
    }
    Ok(id)
}

pub(super) fn operation_path(paths: &Folders, prefix: &str, id: &str) -> Result<PathBuf, Failure> {
    if id.len() != 32 || !id.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("Invalid release staging identity.".into());
    }
    Ok(paths
        .data_dir
        .join("releases")
        .join(format!("{prefix}{id}")))
}

pub(super) fn stage(
    paths: &Folders,
    bundle: &Bundle,
    id: &str,
    retained: &retention::Plan,
) -> Result<(), Failure> {
    let releases = paths.data_dir.join("releases");
    let destination = releases.join(&bundle.id);
    let stage = operation_path(paths, ".stage-", id)?;
    if exists(&stage)? {
        ensure_dir(&stage, true)?;
        fs::remove_dir_all(&stage)?;
        sync(&releases)?;
    }
    ensure_dir(&stage, true)?;
    if exists(&destination)? {
        if Bundle::read(&destination)?.id != bundle.id {
            return Err(conflict(&destination));
        }
    } else {
        let staged_bundle = stage.join("bundle");
        ensure_dir(&staged_bundle, true)?;
        for entry in &bundle.manifest.files {
            let path = staged_bundle.join(&entry.path);
            ensure_dir(parent(&path)?, true)?;
            copy(&bundle.root.join(&entry.path), &path, entry.mode)?;
        }
        copy(
            &bundle.root.join("manifest.json"),
            &staged_bundle.join("manifest.json"),
            0o600,
        )?;
        let staged = Bundle::read(&staged_bundle)?;
        if staged.id != bundle.id {
            return Err("The release changed while being staged.".into());
        }
        sync(&staged_bundle)?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &staged_bundle,
            rustix::fs::CWD,
            &destination,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        sync(&releases)?;
    }
    retained.publish(paths, &stage)?;
    fs::remove_dir(&stage)?;
    sync(&releases)
}

pub(super) fn copy(from: &Path, to: &Path, mode: u32) -> Result<(), Failure> {
    let (mut source, _) = open_regular(from, &REGULAR).map_err(refused_file(from))?;
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(to)?;
    destination.set_permissions(Permissions::from_mode(mode))?;
    io::copy(&mut source, &mut destination)?;
    destination.sync_all()?;
    sync(parent(to)?)
}

pub(super) fn set(
    paths: &Folders,
    old: Option<&Release>,
    next: &Release,
    unit: &[u8],
) -> Result<(), Failure> {
    preflight(paths, old, Some(next))?;
    ensure_link(&paths.launcher, &launcher_target(paths))?;
    let config = reviewq_daemon::runtime_settings::config_path(&paths.data_dir, false);
    if !exists(&config)? {
        let body = wsl::distribution()
            .filter(|value| !value.is_empty())
            .map_or_else(
                || serde_json::json!({}),
                |wsl| serde_json::json!({"wslDistribution":wsl}),
            );
        write_json(&config, &body)?;
    }
    if unit_digest(&paths.unit)?.as_deref() != Some(&next.unit) {
        if HEXLOWER.encode(&Sha256::digest(unit)) != next.unit {
            return Err("Service unit changed after planning.".into());
        }
        write_atomic(&paths.unit, unit, exists(&paths.unit)?)?;
    }
    ensure_link(&current(paths), &release_target(next))?;
    for agent in AGENT_PROVIDERS {
        let wanted = agent_link(paths, agent, next);
        if let Some((previous, target)) = old.and_then(|release| agent_link(paths, agent, release))
            && wanted.as_ref().map(|(path, _)| path) != Some(&previous)
        {
            remove_link(&previous, &target)?;
        }
        if let Some((path, target)) = wanted {
            ensure_dir(parent(&path)?, false)?;
            ensure_link(&path, &target)?;
        }
    }
    Ok(())
}

fn ensure_link(path: &Path, target: &Path) -> Result<(), Failure> {
    let exists = exists(path)?;
    if exists && fs::read_link(path)? == target {
        return Ok(());
    }
    folders::link(path, target, exists)
}

pub(super) fn remove(
    paths: &Folders,
    release: &Release,
    known: &[String],
    operation: &str,
) -> Result<Vec<PathBuf>, Failure> {
    let mut conflicts = Vec::new();
    for (path, target) in AGENT_PROVIDERS
        .iter()
        .filter_map(|agent| agent_link(paths, agent, release))
    {
        if remove_link(&path, &target).is_err() {
            conflicts.push(path);
        }
    }
    if unit_digest(&paths.unit)?.as_deref() == Some(&release.unit) {
        fs::remove_file(&paths.unit)?;
        sync(parent(&paths.unit)?)?;
    }
    let pointer = current(paths);
    if allowed_link(&pointer, std::iter::once(release_target(release))).is_err() {
        conflicts.push(pointer.clone());
    }
    if allowed_link(&paths.launcher, std::iter::once(launcher_target(paths))).is_err() {
        conflicts.push(paths.launcher.clone());
    }
    let mut owned_releases = Vec::new();
    for id in known {
        let directory = paths.data_dir.join("releases").join(id);
        if !exists(&directory)? {
            continue;
        }
        let Ok(bundle) = Bundle::inventory(&directory) else {
            conflicts.push(directory);
            continue;
        };
        if &bundle.id != id || bundle.verify().is_err() {
            conflicts.push(directory);
            continue;
        }
        owned_releases.push((id, directory));
    }
    if !conflicts.is_empty() {
        return Ok(conflicts);
    }
    let tombstones = operation_path(paths, ".remove-", operation)?;
    ensure_dir(&tombstones, true)?;
    for (id, directory) in owned_releases.iter().filter(|(id, _)| *id != &release.id) {
        quarantine(&tombstones, id, directory)?;
    }
    if let Some((id, directory)) = owned_releases.iter().find(|(id, _)| *id == &release.id) {
        quarantine(&tombstones, id, directory)?;
    }
    fs::remove_dir_all(&tombstones)?;
    sync(parent(&tombstones)?)?;
    remove_link(&pointer, &release_target(release))?;
    remove_link(&paths.launcher, &launcher_target(paths))?;
    Ok(conflicts)
}

pub(super) fn quarantine(tombstones: &Path, id: &str, source: &Path) -> Result<(), Failure> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        tombstones.join(id),
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    sync(tombstones)?;
    sync(parent(source)?)
}

fn current(paths: &Folders) -> PathBuf {
    paths.data_dir.join("current")
}

fn release_target(release: &Release) -> PathBuf {
    PathBuf::from("releases").join(&release.id)
}

/// The link `agent` keeps for `release`, with its target through `current`.
fn agent_link(
    paths: &Folders,
    agent: &AgentRegistration,
    release: &Release,
) -> Option<(PathBuf, PathBuf)> {
    let link = agent
        .installer
        .owned_link(release.agents.get(agent.descriptor.id)?)?;
    Some((link.path, current(paths).join(link.target)))
}

fn launcher_target(paths: &Folders) -> PathBuf {
    current(paths).join("bin/reviewq")
}

fn allowed_link(path: &Path, allowed: impl Iterator<Item = PathBuf>) -> Result<(), Failure> {
    if exists(path)? {
        let actual = fs::read_link(path).map_err(|_| conflict(path))?;
        if !allowed.into_iter().any(|target| target == actual) {
            return Err(conflict(path));
        }
    }
    Ok(())
}

fn remove_link(path: &Path, target: &Path) -> Result<(), Failure> {
    allowed_link(path, std::iter::once(target.to_path_buf()))?;
    if exists(path)? {
        fs::remove_file(path)?;
        sync(parent(path)?)?;
    }
    Ok(())
}
