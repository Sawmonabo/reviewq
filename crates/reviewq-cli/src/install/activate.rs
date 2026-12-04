//! `reviewq install --from DIRECTORY`: plans the release, checks everything it will touch,
//! stages it, switches to it and starts its service, and puts the previous release back when
//! the new one does not come up.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use data_encoding::HEXLOWER;
use reviewq_core::Core;
use reviewq_core::providers::agents::commands::DaemonClient;
use reviewq_core::providers::agents::installer::files::{conflict, exists};
use reviewq_daemon::endpoint::{ServiceEndpoint, ServiceIdentity, read_endpoint_with_build};
use reviewq_daemon::runtime_settings;
use reviewq_platform::desktop::windows::WindowsDesktop;
use reviewq_platform::systemd;
use reviewq_store::Store;
use reviewq_utils::fs::AbsolutePath;
use reviewq_utils::text::with_full_stop;
use sha2::Digest;

use super::bundle::Bundle;
use super::folders::Folders;
use super::journal::{Activation, InstallRecord, InstallState, Release, load};
use super::{Failure, agents, bridge, files, retention, start_socket, uninstall, unit, windows};
use crate::client;
use crate::service::{self, StartupCheck};

pub(crate) async fn install(bundle_path: &Path) -> Result<(), Failure> {
    let bundle = Bundle::read(bundle_path)?;
    let paths = Folders::resolve()?;
    let _lock = paths.lock()?;
    let mut record = load(&paths)?;
    if matches!(
        record.state(),
        InstallState::Removing | InstallState::DeletingData
    ) {
        uninstall::finish(&paths).await?;
        record = load(&paths)?;
        // Installing over a record still marked would let a later install delete the new data.
        if matches!(
            record.state(),
            InstallState::Removing | InstallState::DeletingData
        ) {
            return Err(format!(
                "ReviewQ could not finish the interrupted uninstall, so nothing was installed. The lines above say what is still in place. Remove it, or delete {}, then install again.",
                super::journal::journal(&paths).display()
            )
            .into());
        }
    }
    let settings = runtime_settings::Settings::load(&paths.data_dir, false)?;
    // A Windows identity an uninstall could not remove is this installation's to reuse.
    let previous_windows = record
        .active
        .as_ref()
        .and_then(|release| release.windows.clone())
        .or_else(|| record.windows_left.clone());
    unit::loads_unit().await?;
    unit::location(&paths).await?;
    let mut contexts = agents::contexts(&paths, None, Some(&settings), Some(bundle.root.clone()));
    let unit = unit::render(
        &paths,
        &bundle.root.join("packaging/reviewq.service.in"),
        &agents::unit_settings(&contexts),
    )?;
    let records = agents::plan(&contexts).await?;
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
        unit: HEXLOWER.encode(&sha2::Sha256::digest(&unit)),
        agents: records,
        windows: windows::Registration::plan(
            &bundle,
            record
                .pending
                .as_ref()
                .and_then(|operation| operation.next.windows.as_ref())
                .or(record
                    .active
                    .as_ref()
                    .and_then(|release| release.windows.as_ref()))
                // A left identity is adopted only where Windows can still be reached; it
                // otherwise stays recorded for the next uninstall.
                .or(record
                    .windows_left
                    .as_ref()
                    .filter(|_| WindowsDesktop::available())),
        )?,
    };
    agents::check(&contexts, &next).await?;
    let old = record.active.as_ref();
    let staging = match record.pending.as_ref() {
        Some(pending) if pending.next == next => pending.staging.clone(),
        Some(_) => {
            return Err("Retry the exact pending bundle before selecting another release.".into());
        }
        None => files::reserve_stage(&paths)?,
    };
    let retention = retention::Plan::prepare(&paths, old, &bundle, &staging)?;
    let pending = match record.pending.as_ref() {
        Some(pending) => pending.clone(),
        None => {
            files::preflight(&paths, old, None)?;
            start_socket::check(&paths)?;
            bridge::check(&paths, old.is_some())?;
            if let Some(windows) = &next.windows {
                windows.preflight(previous_windows.as_ref()).await?;
            }
            files::check_new_links(&paths, old, &next)?;
            agents::preflight(&contexts, old, &next, false).await?;
            let (was_enabled, was_running) = service::state().await?;
            let store_id = if was_running {
                let previous = old.ok_or("Preserved an unrelated running user service.")?;
                Some(
                    service::ready(&paths, &previous.binary, StartupCheck::Operational)
                        .await?
                        .store_id,
                )
            } else {
                probe(&paths).await?
            };
            if record.store_id.is_some() && record.store_id != store_id {
                // An installed release must keep the store it has been using. After an
                // uninstall nothing uses the retained store, so the install takes the data
                // folder as it is now and says so, and later checks follow that store.
                if old.is_some() {
                    return Err(
                        "The retained store in the installed data directory is missing or changed."
                            .into(),
                    );
                }
                let folder = paths.data_dir.display();
                match &store_id {
                    Some(_) => println!(
                        "ReviewQ's data at {folder} changed while ReviewQ was uninstalled. Installing with the data that is there now."
                    ),
                    None => {
                        println!("ReviewQ's earlier data at {folder} is gone. Installing fresh.")
                    }
                }
                record.store_id.clone_from(&store_id);
            }
            paths.prepare()?;
            record
                .begin_activation(
                    &paths,
                    Activation {
                        next: next.clone(),
                        staging,
                        was_enabled,
                        was_running,
                        store_id,
                        recovery: None,
                    },
                )?
                .clone()
        }
    };
    let old = record.active.clone();
    let old = old.as_ref();
    files::preflight(&paths, old, Some(&next))?;
    let previous_unit = if let Some(previous) = old {
        files::read_unit(&paths.unit)?
            .filter(|unit| HEXLOWER.encode(&sha2::Sha256::digest(unit)) == previous.unit)
    } else {
        None
    };
    bridge::check(&paths, true)?;
    agents::preflight(&contexts, old, &next, true).await?;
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
        let recovered = approve_recovery(&paths, &next, &identity, &mut record).await?;
        // A build that cannot read the saved queue or open the saved source settings is a
        // start that failed, so the previous release is restored.
        service::readable(&paths, &next.binary).await?;
        Ok::<_, Failure>(recovered)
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
                    &mut record,
                )
                .await
                {
                    return Err(format!(
                        "{} Restoring the previous release also failed. {} Run the same install again to retry.",
                        with_full_stop(&error.to_string()),
                        with_full_stop(&restore.to_string())
                    )
                    .into());
                }
                record.roll_back_activation(&paths)?;
                if pending.was_running {
                    service::ready(&paths, &previous.binary, StartupCheck::Operational).await?;
                }
                let preserved = retention.restore(&paths, previous, &next, &mut record.known)
                    .map_err(|cleanup| format!(
                        "{} ReviewQ restored the previous release, but candidate cleanup was interrupted. {}",
                        with_full_stop(&error.to_string()),
                        with_full_stop(&cleanup.to_string())
                    ))?;
                super::journal::save(&paths, &record)?;
                report_preserved(preserved);
                let running = if pending.was_running {
                    ", and it is running again"
                } else {
                    ""
                };
                return Err(format!(
                    "{} ReviewQ restored the previous release{running}.",
                    with_full_stop(&error.to_string())
                )
                .into());
            }
            return Err(error);
        }
    };
    record.finish_activation(&paths, &next, identity.store_id.clone())?;
    let active = service::ready(&paths, &next.binary, StartupCheck::Operational).await?;
    if active.store_id != identity.store_id {
        return Err("A different store started after installation was committed.".into());
    }
    // The whole descriptor: the agents' steps after the start post through the bridge.
    let endpoint: ServiceEndpoint =
        read_endpoint_with_build(&paths.data_dir, &identity.build_digest)?;
    let preserved = retention
        .finish(&paths, &next, &mut record.known)
        .map_err(|error| {
            format!(
                "ReviewQ is active, but release cleanup was interrupted. {}",
                with_full_stop(&error.to_string())
            )
        })?;
    super::journal::save(&paths, &record)?;
    report_preserved(preserved);
    println!(
        "ReviewQ {}\nBundle {}\nDashboard http://{}/\nRuntime configuration {}",
        bundle.manifest.version,
        next.id,
        endpoint.control().browser(),
        runtime_settings::config_path(&paths.data_dir, false).display(),
    );
    let mcp_url = endpoint.control().mcp_url();
    let daemon: Arc<dyn DaemonClient> = Arc::new(client::Daemon(endpoint));
    let closing = agents::after_start(&mut contexts, &next, &mcp_url, &daemon).await;
    if next.windows.is_none() && WindowsDesktop::unreachable() {
        println!(
            "Windows unreachable from WSL, so ReviewQ set up no Windows desktop notifications. Retry install once /mnt/c is available."
        );
    }
    agents::print(&closing);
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

async fn activate(
    paths: &Folders,
    contexts: &agents::Agents,
    old: Option<&Release>,
    previous_windows: Option<&windows::Registration>,
    next: &Release,
    unit: &[u8],
    store_id: Option<&str>,
) -> Result<ServiceIdentity, Failure> {
    start_socket::stop().await?;
    if service::state().await?.1 {
        service::switch("stop").await?;
    }
    let stopped_store = probe(paths).await?;
    if store_id.is_some_and(|id| stopped_store.as_deref() != Some(id)) {
        return Err("The retained data changed during activation.".into());
    }
    files::set(paths, old, next, unit)?;
    start_socket::write(paths)?;
    agents::activate(contexts, old, next).await?;
    if let Some(windows) = &next.windows {
        let release = paths.data_dir.join("releases").join(&next.id);
        windows.set(&release, previous_windows).await?;
    }
    systemd::daemon_reload().await?;
    unit::location(paths).await?;
    start_socket::open().await;
    // Only a first install turns on starting at login; an update keeps the user's choice.
    if old.is_none() {
        service::switch("enable").await?;
    }
    service::switch("start").await?;
    let identity = service::ready(paths, &next.binary, StartupCheck::Identity).await?;
    if stopped_store.is_some_and(|id| id != identity.store_id) {
        return Err("The started service did not retain the verified store.".into());
    }
    Ok(identity)
}

/// Puts `previous` back after the activation of `pending` failed. Its steps are its own: it
/// switches each agent back and never removes one.
async fn rollback(
    paths: &Folders,
    contexts: &agents::Agents,
    previous: &Release,
    previous_unit: Option<Vec<u8>>,
    pending: &Activation,
    record: &mut InstallRecord,
) -> Result<(), Failure> {
    files::preflight(paths, Some(previous), Some(&pending.next))?;
    let bundle = Bundle::inventory(&paths.data_dir.join("releases").join(&previous.id))?;
    bundle.verify()?;
    if bundle.id != previous.id {
        return Err("The previous release could not be verified.".into());
    }
    let unit = match previous_unit {
        Some(unit) => unit,
        None => verified_unit(paths, contexts, previous, &bundle)?,
    };
    // Every release this build rolls back to has the start socket. It gets it back now,
    // running or not, so Start works however the rollback ends; nothing may start the service
    // through it meanwhile.
    start_socket::stop().await?;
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
    // Getting the previous release back matters more than the socket, so a socket that cannot
    // be written, such as for a foreign file at its path or an unreadable `runtime.json`, is
    // reported and left shut instead of ending the rollback here; the previous release's
    // repair at its next start tries again. Stopping it above stays fatal, since an open socket
    // could start the service in the middle of the swap.
    let reopen = match start_socket::write(paths) {
        Ok(_) => true,
        Err(error) => {
            start_socket::report_shut(&error);
            false
        }
    };
    agents::restore(contexts, &pending.next, previous, &unit).await?;
    if let Some(windows) = &previous.windows {
        windows
            .set(&bundle.root, pending.next.windows.as_ref())
            .await?;
    } else if let Some(windows) = &pending.next.windows {
        windows.remove().await?;
    }
    systemd::daemon_reload().await?;
    if reopen {
        start_socket::open().await;
    }
    service::switch(if pending.was_enabled {
        "enable"
    } else {
        "disable"
    })
    .await?;
    if pending.was_running {
        service::switch("start").await?;
        let identity = service::ready(paths, &previous.binary, StartupCheck::Identity).await?;
        if identity.store_id != expected_store {
            return Err("The previous service opened a different store.".into());
        }
        approve_recovery(paths, previous, &identity, record).await?;
    }
    Ok(())
}

/// The unit `release` installed, rendered again from its own template. Each agent gives the
/// settings an earlier release may have rendered; every combination is tried in order, the
/// first agent's choice outermost.
fn verified_unit(
    paths: &Folders,
    contexts: &agents::Agents,
    release: &Release,
    bundle: &Bundle,
) -> Result<Vec<u8>, Failure> {
    let template = bundle.root.join("packaging/reviewq.service.in");
    for settings in agents::earlier_unit_settings(contexts, release) {
        let unit = unit::render(paths, &template, &settings)?;
        if HEXLOWER.encode(&sha2::Sha256::digest(&unit)) == release.unit {
            return Ok(unit);
        }
    }
    Err("The previous service unit no longer matches its installation.".into())
}

/// The identity of the stopped data directory's store, which must be one this build opens.
/// `None` when the data directory has no store.
pub(super) async fn probe(paths: &Folders) -> Result<Option<String>, Failure> {
    stored(paths, true).await
}

/// Records that the service of `release` may recover against the store it opened, then waits
/// until it has.
async fn approve_recovery(
    paths: &Folders,
    release: &Release,
    identity: &ServiceIdentity,
    record: &mut InstallRecord,
) -> Result<ServiceIdentity, Failure> {
    record.approve_recovery(paths, &release.id, &identity.store_id)?;
    let recovered = service::ready(paths, &release.binary, StartupCheck::Recovered).await?;
    if recovered.store_id != identity.store_id {
        return Err("The service completed recovery against a different store.".into());
    }
    Ok(recovered)
}

/// The identity of the stopped data directory's store. `supported` also requires it to be one this
/// build opens; without it the store may be another build's, known only by its identity.
async fn stored(paths: &Folders, supported: bool) -> Result<Option<String>, Failure> {
    let database = paths.data_dir.join("reviewq.sqlite3");
    match database.symlink_metadata() {
        Ok(_) => {
            let path = AbsolutePath::from_canonical(database.clone())?;
            let identity = if supported {
                Core::probe(path, reviewq_agents::AGENT_PROVIDERS).await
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
                let sidecar = paths.data_dir.join(name);
                if exists(&sidecar)? {
                    return Err(conflict(&sidecar));
                }
            }
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
