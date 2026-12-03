use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use reviewq_core::Core;
use reviewq_core::providers::agents::commands::DaemonClient;
use reviewq_core::providers::agents::installer::AgentRecord;
use reviewq_platform::desktop::windows::WindowsDesktop;
use reviewq_platform::folders::find_executable;
use reviewq_platform::systemd;
use reviewq_store::Store;
use serde::{Deserialize, Serialize};
use sha2::Digest;

pub(crate) mod agents;
pub(crate) mod bridge;
pub(crate) mod build;
mod bundle;
pub(crate) mod data;
mod files;
mod managed;
pub(crate) mod paths;
mod retention;
pub(crate) mod start_door;
pub(crate) mod uninstall;
mod windows;
use crate::{native_client, service};
use bundle::Bundle;
use data_encoding::HEXLOWER;
pub(crate) use managed::{Managed, Unmanaged};
use paths::Paths;
pub(crate) use retention::PREVIOUS_ASSETS;
use reviewq_core::providers::agents::installer::files::{conflict, exists, read_json, write_json};
use reviewq_daemon::runtime_settings;
use reviewq_utils::fs::AbsolutePath;
use reviewq_utils::text::with_full_stop;
use service::StartupCheck;

pub(crate) type Failure = Box<dyn std::error::Error + Send + Sync>;

pub(crate) fn verify_bundle(path: &Path) -> Result<(), Failure> {
    let bundle = Bundle::read(path)?;
    println!("{} {}", bundle.manifest.version, bundle.id);
    Ok(())
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    id: String,
    pub binary: String,
    pub store: i64,
    unit: String,
    /// Each agent's record, by the agent's ID, for the agents this release set up.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, AgentRecord>,
    #[serde(default)]
    windows: Option<windows::Registration>,
}

impl Release {
    pub(crate) fn windows_sender(&self) -> Result<Option<WindowsDesktop>, Failure> {
        self.windows
            .as_ref()
            .map(windows::Registration::sender)
            .transpose()
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    next: Release,
    staging: String,
    was_enabled: bool,
    was_running: bool,
    store_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<RecoveryApproval>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecoveryApproval {
    release_id: String,
    store_id: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Inventory {
    active: Option<Release>,
    store_id: Option<String>,
    pending: Option<Activation>,
    known: Vec<String>,
    removing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    removal_stage: Option<String>,
    /// Set once a data deletion's checks have passed, until the data is gone. `store_id`
    /// names the store being deleted, and the record is deleted last. A refused deletion
    /// leaves it unset, so the data counts as kept.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deleting_data: bool,
    /// The Windows notification identity an uninstall has yet to remove. The next uninstall
    /// removes it and the next install adopts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_left: Option<windows::Registration>,
}

impl Inventory {
    /// Whether the record holds nothing, so it can be deleted.
    fn is_empty(&self) -> bool {
        self.active.is_none()
            && self.store_id.is_none()
            && self.pending.is_none()
            && self.known.is_empty()
            && !self.removing
            && self.removal_stage.is_none()
            && !self.deleting_data
            && self.windows_left.is_none()
    }
}

fn journal(paths: &Paths) -> PathBuf {
    paths.state.join("install.json")
}

fn load(paths: &Paths) -> Result<Inventory, Failure> {
    Ok(read_json(&journal(paths))?.unwrap_or_default())
}

pub(crate) fn installed(paths: &Paths) -> Result<Option<Release>, Failure> {
    let inventory = load(paths)?;
    if inventory.pending.is_some() || inventory.removing {
        return Err("Complete the interrupted ReviewQ installation or removal first.".into());
    }
    Ok(inventory.active)
}

pub(crate) fn active(paths: &Paths) -> Result<Release, Failure> {
    let active = installed(paths)?.ok_or("ReviewQ is not installed for this profile.")?;
    files::verify_current(paths, &active)?;
    if files::unit_digest(&paths.unit)?.as_deref() != Some(&active.unit) {
        return Err(conflict(&paths.unit));
    }
    Ok(active)
}

pub(crate) fn verify_unit(paths: &Paths) -> Result<(), Failure> {
    let inventory = load(paths)?;
    let digest = files::unit_digest(&paths.unit)?.ok_or("ReviewQ has no installed user unit.")?;
    if inventory
        .active
        .iter()
        .chain(inventory.pending.iter().map(|step| &step.next))
        .any(|release| release.unit == digest)
    {
        return Ok(());
    }
    Err(conflict(&paths.unit))
}

pub(crate) async fn install(bundle_path: &Path) -> Result<(), Failure> {
    let bundle = Bundle::read(bundle_path)?;
    let paths = Paths::resolve()?;
    let _lock = paths.lock()?;
    let mut inventory = load(&paths)?;
    if inventory.removing || inventory.deleting_data {
        uninstall::finish(&paths).await?;
        inventory = load(&paths)?;
        // Installing over a record still marked would let a later install delete the new data.
        if inventory.removing || inventory.deleting_data {
            return Err(format!(
                "ReviewQ could not finish the interrupted uninstall, so nothing was installed. The lines above say what is still in place. Remove it, or delete {}, then install again.",
                journal(&paths).display()
            )
            .into());
        }
    }
    let settings = runtime_settings::Settings::load(&paths.profile, false)?;
    // A Windows identity an uninstall could not remove is this installation's to reuse.
    let previous_windows = inventory
        .active
        .as_ref()
        .and_then(|release| release.windows.clone())
        .or_else(|| inventory.windows_left.clone());
    service::loads_unit().await?;
    service::unit_location(&paths).await?;
    let mut contexts = agents::contexts(&paths, None, Some(&settings), Some(bundle.root.clone()));
    let unit = service::unit(
        &paths,
        &bundle.root.join("packaging/reviewq.service.in"),
        &agents::unit_settings(&contexts),
    )?;
    let mut records = BTreeMap::new();
    for (agent, cx) in &contexts {
        if let Some(record) = agent.installer.plan(cx).await.map_err(agents::failed)? {
            records.insert(agent.descriptor.id.to_owned(), record);
        }
    }
    let next = Release {
        id: bundle.id.clone(),
        binary: bundle
            .manifest
            .files
            .iter()
            .find(|item| item.path == "bin/reviewq")
            .ok_or("Missing executable.")?
            .sha256
            .clone(),
        store: bundle.manifest.store,
        unit: HEXLOWER.encode(&sha2::Sha256::digest(&unit)),
        agents: records,
        windows: windows::Registration::plan(
            &bundle,
            inventory
                .pending
                .as_ref()
                .and_then(|operation| operation.next.windows.as_ref())
                .or(inventory
                    .active
                    .as_ref()
                    .and_then(|release| release.windows.as_ref()))
                // A left identity is adopted only where Windows can still be reached; it
                // otherwise stays recorded for the next uninstall.
                .or(inventory
                    .windows_left
                    .as_ref()
                    .filter(|_| WindowsDesktop::available())),
        )?,
    };
    for (agent, cx) in &contexts {
        if let Some(record) = next.agents.get(agent.descriptor.id) {
            agent
                .installer
                .check(cx, record)
                .await
                .map_err(agents::failed)?;
        }
    }
    let old = inventory.active.as_ref();
    let staging = match inventory.pending.as_ref() {
        Some(pending) if pending.next == next => pending.staging.clone(),
        Some(_) => {
            return Err("Retry the exact pending bundle before selecting another release.".into());
        }
        None => files::reserve_stage(&paths)?,
    };
    let retention = retention::Plan::prepare(&paths, old, &bundle, &inventory.known, &staging)?;
    let pending = match inventory.pending.as_ref() {
        Some(pending) => pending,
        None => {
            files::preflight(&paths, old, None)?;
            start_door::check(&paths)?;
            bridge::check(&paths, old.is_some())?;
            if let Some(windows) = &next.windows {
                windows.preflight(previous_windows.as_ref()).await?;
            }
            files::check_new_links(&paths, old, &next)?;
            preflight(&contexts, old, &next, false).await?;
            let (was_enabled, was_running) = service::state().await?;
            let store_id = if was_running {
                let previous = old.ok_or("Preserved an unrelated running user service.")?;
                Some(
                    service::ready(
                        &paths,
                        &previous.binary,
                        previous.store,
                        StartupCheck::Operational,
                    )
                    .await?
                    .store_id,
                )
            } else {
                probe(&paths).await?
            };
            if inventory.store_id.is_some() && inventory.store_id != store_id {
                // An installed release must keep the store it has been using. After an
                // uninstall nothing uses the retained store, so the install takes the data
                // folder as it is now and says so, and later checks follow that store.
                if old.is_some() {
                    return Err(
                        "The installed profile's retained store is missing or changed.".into(),
                    );
                }
                let folder = paths.profile.display();
                match &store_id {
                    Some(_) => println!(
                        "ReviewQ's data at {folder} changed while ReviewQ was uninstalled. Installing with the data that is there now."
                    ),
                    None => {
                        println!("ReviewQ's earlier data at {folder} is gone. Installing fresh.")
                    }
                }
                inventory.store_id.clone_from(&store_id);
            }
            paths.prepare()?;
            if !inventory.known.iter().any(|id| id == &next.id) {
                inventory.known.push(next.id.clone());
            }
            inventory.pending = Some(Activation {
                next: next.clone(),
                staging,
                was_enabled,
                was_running,
                store_id,
                recovery: None,
            });
            write_json(&journal(&paths), &inventory)?;
            inventory
                .pending
                .as_ref()
                .ok_or("Activation was not recorded.")?
        }
    };
    let pending = pending.clone();
    let old = inventory.active.clone();
    let old = old.as_ref();
    files::preflight(&paths, old, Some(&next))?;
    let previous_unit = if let Some(previous) = old {
        files::read_unit(&paths.unit)?
            .filter(|unit| HEXLOWER.encode(&sha2::Sha256::digest(unit)) == previous.unit)
    } else {
        None
    };
    bridge::check(&paths, true)?;
    preflight(&contexts, old, &next, true).await?;
    retention.record(&paths)?;
    files::stage(&paths, &bundle, &pending.staging, &retention)?;
    let result = async {
        let identity = activate(
            &paths,
            &contexts,
            old,
            previous_windows.as_ref(),
            &next,
            &unit,
            pending.store_id.as_deref(),
        )
        .await?;
        authorize_recovery(&paths, &next, &identity, &mut inventory).await
    }
    .await;
    let identity = match result {
        Ok(identity) => identity,
        Err(error) => {
            if let Some(previous) = old {
                // The activation stays recorded when the previous release cannot be put
                // back, so running the same install again retries both steps.
                if let Err(restore) = rollback(
                    &paths,
                    &contexts,
                    previous,
                    previous_unit,
                    &pending,
                    &mut inventory,
                )
                .await
                {
                    return Err(format!(
                        "{error} Restoring the previous release also failed: {restore} Run the same install again to retry."
                    )
                    .into());
                }
                inventory.pending = None;
                write_json(&journal(&paths), &inventory)?;
                if pending.was_running {
                    service::ready(
                        &paths,
                        &previous.binary,
                        previous.store,
                        StartupCheck::Operational,
                    )
                    .await?;
                }
                let preserved = retention.restore(&paths, previous, &next, &mut inventory.known)
                    .map_err(|cleanup| format!("{error} ReviewQ restored the previous release, but candidate cleanup was interrupted: {cleanup}"))?;
                write_json(&journal(&paths), &inventory)?;
                report_preserved(preserved);
                let running = if pending.was_running {
                    ", and it is running again"
                } else {
                    ""
                };
                return Err(
                    format!("{error} ReviewQ restored the previous release{running}.").into(),
                );
            }
            return Err(error);
        }
    };
    inventory.active = Some(next.clone());
    inventory.store_id = Some(identity.store_id.clone());
    inventory.pending = None;
    if next.windows.is_some() {
        inventory.windows_left = None;
    }
    write_json(&journal(&paths), &inventory)?;
    let active =
        service::ready(&paths, &next.binary, next.store, StartupCheck::Operational).await?;
    if active.store_id != identity.store_id {
        return Err("A different store started after installation was committed.".into());
    }
    let endpoint =
        reviewq_daemon::endpoint::read_endpoint_with_build(&paths.profile, &identity.build_digest)?;
    let preserved = retention
        .finish(&paths, &next, &mut inventory.known)
        .map_err(|error| {
            format!("ReviewQ is active, but release cleanup was interrupted: {error}")
        })?;
    write_json(&journal(&paths), &inventory)?;
    for path in preserved {
        eprintln!(
            "Preserved a modified installation entry at {}.",
            path.display()
        );
    }
    println!(
        "ReviewQ {}\nBundle {}\nDashboard http://{}/\nRuntime configuration {}",
        bundle.manifest.version,
        next.id,
        endpoint.browser(),
        runtime_settings::config_path(&paths.profile, false).display(),
    );
    let mcp_url = endpoint.mcp_url();
    let daemon: Arc<dyn DaemonClient> = Arc::new(native_client::Daemon(endpoint));
    let mut closing = Vec::new();
    for (agent, cx) in &mut contexts {
        cx.mcp_url = Some(mcp_url.clone());
        cx.daemon = Some(daemon.clone());
        let report = agent
            .installer
            .after_start(cx, next.agents.get(agent.descriptor.id))
            .await;
        agents::print(&report.lines);
        closing.extend(report.closing);
    }
    if next.windows.is_none() && WindowsDesktop::unreachable() {
        println!(
            "Windows unreachable from WSL, so ReviewQ set up no Windows desktop notifications. Retry install once /mnt/c is available."
        );
    }
    agents::print(&closing);
    Ok(())
}

/// Each agent's check that refuses an entry neither release owns: before the first pass
/// changes anything, and again in the second with `retry` set.
async fn preflight(
    contexts: &agents::Agents,
    old: Option<&Release>,
    next: &Release,
    retry: bool,
) -> Result<(), Failure> {
    for (agent, cx) in contexts {
        let old = old.map(|release| agents::entry(release, agent));
        agent
            .installer
            .preflight(cx, old, agents::entry(next, agent), retry)
            .await
            .map_err(agents::failed)?;
    }
    Ok(())
}

fn report_preserved(entries: Vec<PathBuf>) {
    for path in entries {
        eprintln!(
            "Preserved a modified installation entry at {}.",
            path.display()
        );
    }
}

async fn authorize_recovery(
    paths: &Paths,
    release: &Release,
    identity: &reviewq_daemon::endpoint::ServiceIdentity,
    inventory: &mut Inventory,
) -> Result<reviewq_daemon::endpoint::ServiceIdentity, Failure> {
    let pending = inventory
        .pending
        .as_mut()
        .ok_or("The activation journal is missing.")?;
    pending.recovery = Some(RecoveryApproval {
        release_id: release.id.clone(),
        store_id: identity.store_id.clone(),
    });
    write_json(&journal(paths), inventory)?;
    let recovered = service::ready(
        paths,
        &release.binary,
        release.store,
        StartupCheck::Recovered,
    )
    .await?;
    if recovered.store_id != identity.store_id {
        return Err("The service completed recovery against a different store.".into());
    }
    Ok(recovered)
}

async fn activate(
    paths: &Paths,
    contexts: &agents::Agents,
    old: Option<&Release>,
    previous_windows: Option<&windows::Registration>,
    next: &Release,
    unit: &[u8],
    store_id: Option<&str>,
) -> Result<reviewq_daemon::endpoint::ServiceIdentity, Failure> {
    start_door::stop().await?;
    if service::state().await?.1 {
        service::switch("stop").await?;
    }
    let stopped_store = probe(paths).await?;
    if store_id.is_some_and(|id| stopped_store.as_deref() != Some(id)) {
        return Err("The retained data changed during activation.".into());
    }
    files::set(paths, old, next, unit)?;
    start_door::write(paths)?;
    for (agent, cx) in contexts {
        let old = old.map(|release| agents::entry(release, agent));
        agent
            .installer
            .activate(cx, old, agents::entry(next, agent))
            .await
            .map_err(agents::failed)?;
    }
    if let Some(windows) = &next.windows {
        let release = paths.profile.join("releases").join(&next.id);
        windows.set(&release, previous_windows).await?;
    }
    systemd::daemon_reload().await?;
    service::unit_location(paths).await?;
    start_door::open().await;
    // Only a first install turns on starting at login; an update keeps the user's choice.
    if old.is_none() {
        service::switch("enable").await?;
    }
    service::switch("start").await?;
    let identity = service::ready(paths, &next.binary, next.store, StartupCheck::Identity).await?;
    if stopped_store.is_some_and(|id| id != identity.store_id) {
        return Err("The started service did not retain the verified store.".into());
    }
    Ok(identity)
}

async fn rollback(
    paths: &Paths,
    contexts: &agents::Agents,
    previous: &Release,
    previous_unit: Option<Vec<u8>>,
    pending: &Activation,
    inventory: &mut Inventory,
) -> Result<(), Failure> {
    files::preflight(paths, Some(previous), Some(&pending.next))?;
    let bundle = Bundle::inventory(&paths.profile.join("releases").join(&previous.id))?;
    bundle.verify()?;
    if bundle.id != previous.id || bundle.manifest.store != previous.store {
        return Err("The previous release could not be verified.".into());
    }
    let unit = match previous_unit {
        Some(unit) => unit,
        None => verified_unit(paths, contexts, previous, &bundle)?,
    };
    // The previous release's own program says whether it has the door. One that has it gets
    // it back now, running or not, so Start works however the rollback ends; nothing may
    // start the service through it meanwhile. One from before the door has no `start-door`
    // command and would never remove it, so it goes.
    let door = start_door::supported(&bundle.root.join("bin/reviewq")).await;
    if door {
        start_door::stop().await?;
    } else {
        start_door::retire().await?;
    }
    if service::state().await?.1 {
        service::switch("stop").await?;
    }
    let expected_store = pending
        .store_id
        .as_deref()
        .ok_or("The previous installation has no verified store identity.")?;
    // Only whose store it is: the new release may be the reason this one is coming back, as
    // when it cannot read data the previous release made, and the previous release verifies
    // its own store when it starts.
    if stored(paths, false).await?.as_deref() != Some(expected_store) {
        return Err("The previous installation's retained store is missing or changed.".into());
    }
    files::set(paths, Some(&pending.next), previous, &unit)?;
    // Getting the previous release back matters more than the door, so a door that cannot be
    // written, such as for a foreign file at its path or an unreadable `runtime.json`, is
    // reported and left shut instead of ending the rollback here; the previous release's
    // repair at its next start tries again. Stopping it above stays fatal, since an open door
    // could start the service in the middle of the swap.
    let reopen = door
        && match start_door::write(paths) {
            Ok(_) => true,
            Err(error) => {
                start_door::report_shut(&error);
                false
            }
        };
    if !door {
        start_door::remove(paths)?;
    }
    // Back to the previous release, with the failed one as `old`. An agent the previous
    // release set up gets the home its unit named.
    for (agent, cx) in contexts {
        let mut cx = cx.clone();
        if previous.agents.contains_key(agent.descriptor.id) {
            cx.agent_home_is_explicit = service::unit_names(&unit, agent.descriptor.home.variable);
        }
        agent
            .installer
            .activate(
                &cx,
                Some(agents::entry(&pending.next, agent)),
                agents::entry(previous, agent),
            )
            .await
            .map_err(agents::failed)?;
    }
    if let Some(windows) = &previous.windows {
        windows
            .set(&bundle.root, pending.next.windows.as_ref())
            .await?;
    } else if let Some(windows) = &pending.next.windows {
        windows.remove().await?;
    }
    systemd::daemon_reload().await?;
    if reopen {
        start_door::open().await;
    }
    service::switch(if pending.was_enabled {
        "enable"
    } else {
        "disable"
    })
    .await?;
    if pending.was_running {
        service::switch("start").await?;
        let identity = service::ready(
            paths,
            &previous.binary,
            previous.store,
            StartupCheck::Identity,
        )
        .await?;
        if identity.store_id != expected_store {
            return Err("The previous service opened a different store.".into());
        }
        authorize_recovery(paths, previous, &identity, inventory).await?;
    }
    Ok(())
}

/// The unit `release` installed, rendered again from its own template. Each agent gives the
/// settings an earlier release may have rendered; every combination is tried in order, the
/// first agent's choice outermost.
fn verified_unit(
    paths: &Paths,
    contexts: &agents::Agents,
    release: &Release,
    bundle: &Bundle,
) -> Result<Vec<u8>, Failure> {
    let template = bundle.root.join("packaging/reviewq.service.in");
    let mut combinations = vec![Vec::new()];
    for (agent, cx) in contexts {
        let choices = agent
            .installer
            .earlier_unit_settings(cx, release.agents.get(agent.descriptor.id));
        combinations = combinations
            .into_iter()
            .flat_map(|chosen: Vec<(&str, _)>| {
                choices.iter().map(move |setting| {
                    let mut chosen = chosen.clone();
                    chosen.push((agent.descriptor.id, setting.clone()));
                    chosen
                })
            })
            .collect();
    }
    for settings in combinations {
        let unit = service::unit(paths, &template, &settings)?;
        if HEXLOWER.encode(&sha2::Sha256::digest(&unit)) == release.unit {
            return Ok(unit);
        }
    }
    Err("The previous service unit no longer matches its installation.".into())
}

/// The identity of the stopped profile's store, which must be one this build opens. `None`
/// when the profile has no store.
async fn probe(paths: &Paths) -> Result<Option<String>, Failure> {
    stored(paths, true).await
}

/// The identity of the stopped profile's store. `supported` also requires it to be one this
/// build opens; without it the store may be another build's, known only by its identity.
async fn stored(paths: &Paths, supported: bool) -> Result<Option<String>, Failure> {
    let database = paths.profile.join("reviewq.sqlite3");
    match database.symlink_metadata() {
        Ok(_) => {
            let path = AbsolutePath::from_canonical(database.clone())?;
            let identity = if supported {
                Core::probe(path).await
            } else {
                Store::probe_identity(path).await
            }
            .map_err(|error| {
                let file = database.display();
                if error.is_other_build() {
                    format!(
                        "This build cannot read ReviewQ's data at {file}: a different build made it. To start fresh on this build, run `reviewq uninstall`, move that file away, then install again."
                    )
                } else {
                    format!("Cannot verify {file}. {}", with_full_stop(&error.to_string()))
                }
            })?;
            Ok(Some(identity.store_id.to_string()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            for name in [
                "reviewq.sqlite3-wal",
                "reviewq.sqlite3-shm",
                "reviewq.sqlite3-journal",
            ] {
                let sidecar = paths.profile.join(name);
                if exists(&sidecar)? {
                    return Err(conflict(&sidecar));
                }
            }
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn native_command(paths: &Paths, provider: &str, configured: Option<&str>) -> Option<PathBuf> {
    let default = paths.home.join(".local/bin").join(provider);
    find_executable(configured.or_else(|| default.to_str())?)
}
