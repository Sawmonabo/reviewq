use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::installer::InstallContext;
use reviewq_daemon::endpoint::ServiceEndpoint;
use reviewq_daemon::installation::{Installation, InstallationLock, StartupPermission};
use reviewq_platform::desktop::windows::WindowsDesktop;
use reviewq_protocol::api::system::SystemMode;
use tokio::sync::watch;

use super::activate::probe;
use super::folders::Folders;
use super::journal::{InstallState, Release, load};
use super::{Failure, agents, bridge, files, owned_data, start_socket, uninstall};
use crate::service;

/// The installed service: `serve --managed`, started by its user unit.
pub(crate) struct Managed {
    paths: Folders,
    release: Release,
    expected_store: Option<String>,
    folders: owned_data::Folders,
}

impl Managed {
    pub(crate) async fn verify(data_dir: &Path, digest: &str) -> Result<Self, Failure> {
        let paths = Folders::resolve()?;
        if paths.data_dir != data_dir {
            return Err(
                "The managed service's data directory does not match the installation.".into(),
            );
        }
        let record = load(&paths)?;
        if record.state() == InstallState::Removing {
            return Err("Finish uninstalling ReviewQ before starting the user service.".into());
        }
        let pending = record.pending.as_ref();
        let release = pending
            .map(|operation| &operation.next)
            .into_iter()
            .chain(record.active.as_ref())
            .find(|record| record.binary == digest && files::verify_current(&paths, record).is_ok())
            .cloned()
            .ok_or("The managed executable does not match the active or pending release.")?;
        let expected_store = pending
            .and_then(|operation| {
                operation.store_id.clone().or_else(|| {
                    operation
                        .recovery
                        .as_ref()
                        .filter(|approval| approval.release_id == release.id)
                        .map(|approval| approval.store_id.clone())
                })
            })
            .or(record.store_id);
        if (pending.is_none() || expected_store.is_some()) && probe(&paths).await? != expected_store
        {
            return Err(
                "The retained store does not match the installed ReviewQ data directory.".into(),
            );
        }
        Ok(Self {
            folders: owned_data::Folders::installed(&paths),
            paths,
            release,
            expected_store,
        })
    }
}

impl Installation for Managed {
    fn mode(&self) -> SystemMode {
        SystemMode::Installed
    }

    fn check_store(&self, id: &str) -> Result<(), Failure> {
        if self.expected_store.as_deref().is_some_and(|old| old != id) {
            return Err("The managed daemon opened a different store.".into());
        }
        Ok(())
    }

    fn wait(
        &self,
        id: &str,
        permission: StartupPermission,
        mut shutdown: watch::Receiver<bool>,
    ) -> BoxFuture<'_, Result<bool, Failure>> {
        let id = id.to_owned();
        Box::pin(async move {
            loop {
                if *shutdown.borrow_and_update() {
                    return Ok(false);
                }
                let state = load(&self.paths)?;
                if state.state() == InstallState::Removing {
                    return Ok(false);
                }
                if let Some(pending) = state.pending {
                    if permission == StartupPermission::Recover
                        && pending.recovery.as_ref().is_some_and(|approval| {
                            approval.release_id == self.release.id && approval.store_id == id
                        })
                    {
                        return Ok(true);
                    }
                } else {
                    if state.active.as_ref() != Some(&self.release)
                        || state.store_id.as_deref() != Some(id.as_str())
                    {
                        return Err("The accepted activation does not match this service.".into());
                    }
                    return Ok(true);
                }
                tokio::select! {
                    _ = shutdown.changed() => {},
                    () = tokio::time::sleep(Duration::from_millis(100)) => {},
                }
            }
        })
    }

    fn windows_sender(&self) -> Result<Option<WindowsDesktop>, Failure> {
        self.release.windows_sender()
    }

    fn agent_context(
        &self,
        descriptor: &AgentDescriptor,
        command: Option<PathBuf>,
    ) -> Option<InstallContext> {
        Some(agents::context(
            &self.paths,
            descriptor,
            None,
            command,
            None,
        ))
    }

    fn data_size(&self) -> Option<u64> {
        self.folders.size()
    }

    fn unit(&self) -> Option<&'static str> {
        Some(service::UNIT)
    }

    fn try_lock(&self) -> Result<Option<InstallationLock>, Failure> {
        Ok(self.paths.try_lock()?.map(InstallationLock::new))
    }

    fn lock_after_start(&self) -> BoxFuture<'_, Result<Option<InstallationLock>, Failure>> {
        Box::pin(async move {
            Ok(self
                .paths
                .lock_after_start()
                .await?
                .map(InstallationLock::new))
        })
    }

    fn wait_unlocked(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.paths.wait_unlocked())
    }

    fn start_uninstall(&self, delete_data: bool) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(uninstall::start_job(&self.paths, delete_data))
    }

    fn repair_start_socket(&self) -> BoxFuture<'static, ()> {
        Box::pin(start_socket::repair_after_start(self.paths.clone()))
    }

    fn publish_bridge(&self, endpoint: &ServiceEndpoint) -> Result<(), Failure> {
        bridge::publish(endpoint)
    }

    fn clear_bridge(&self, endpoint: &ServiceEndpoint) -> Result<(), Failure> {
        bridge::clear(endpoint)
    }
}

/// A foreground or validation run, which no installation started.
pub(crate) struct Unmanaged {
    validation: bool,
    folders: owned_data::Folders,
}

impl Unmanaged {
    /// A run on `data_dir`. Its data is the installation's when it runs on the installed
    /// data directory outside validation.
    pub(crate) fn new(data_dir: &Path, validation: bool) -> Self {
        let folders = match Folders::resolve()
            .ok()
            .filter(|paths| !validation && paths.data_dir == data_dir)
        {
            Some(paths) => owned_data::Folders::installed(&paths),
            None => owned_data::Folders::other(data_dir),
        };
        Self {
            validation,
            folders,
        }
    }
}

impl Installation for Unmanaged {
    fn mode(&self) -> SystemMode {
        if self.validation {
            SystemMode::Validation
        } else {
            SystemMode::Foreground
        }
    }

    fn check_store(&self, _id: &str) -> Result<(), Failure> {
        Ok(())
    }

    fn wait(
        &self,
        _id: &str,
        _permission: StartupPermission,
        _shutdown: watch::Receiver<bool>,
    ) -> BoxFuture<'_, Result<bool, Failure>> {
        Box::pin(async { Ok(true) })
    }

    fn windows_sender(&self) -> Result<Option<WindowsDesktop>, Failure> {
        Ok(None)
    }

    fn agent_context(
        &self,
        _descriptor: &AgentDescriptor,
        _command: Option<PathBuf>,
    ) -> Option<InstallContext> {
        None
    }

    fn data_size(&self) -> Option<u64> {
        self.folders.size()
    }

    fn unit(&self) -> Option<&'static str> {
        None
    }

    fn try_lock(&self) -> Result<Option<InstallationLock>, Failure> {
        Ok(None)
    }

    fn lock_after_start(&self) -> BoxFuture<'_, Result<Option<InstallationLock>, Failure>> {
        Box::pin(async { Ok(None) })
    }

    fn wait_unlocked(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn start_uninstall(&self, _delete_data: bool) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }

    fn repair_start_socket(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn publish_bridge(&self, _endpoint: &ServiceEndpoint) -> Result<(), Failure> {
        Ok(())
    }

    fn clear_bridge(&self, _endpoint: &ServiceEndpoint) -> Result<(), Failure> {
        Ok(())
    }
}
