//! What the service asks of the installation it runs in. The command hands it in, one way for
//! the installed service and one for a foreground or validation run, so the service never
//! names the installer, its record or its files.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::installer::{InstallContext, InstallFailure, InstallLock};
use reviewq_platform::desktop::windows::WindowsDesktop;
use reviewq_protocol::api::system::SystemMode;
use reviewq_transport::ServiceEndpoint;
use tokio::sync::watch;

use crate::Error;

/// The installation the service runs in. Outside the installed service every step that
/// belongs to the installed service does nothing.
pub trait Installation: Send + Sync {
    /// What the System page says this service is.
    fn mode(&self) -> SystemMode;

    /// Fails when the store the service opened, of format `format`, is not the one the
    /// installation expects.
    fn check_store(&self, store_id: &str, format: i64) -> Result<(), Error>;

    /// Waits until the installer allows `permission` for the store `store_id`. `false` when
    /// the service is to stop instead.
    fn wait(
        &self,
        store_id: &str,
        permission: StartupPermission,
        shutdown: watch::Receiver<bool>,
    ) -> BoxFuture<'_, Result<bool, Error>>;

    /// The Windows notification sender the installed release names, if any.
    fn windows_sender(&self) -> Result<Option<WindowsDesktop>, Error>;

    /// The context of the install steps of the agent `descriptor` declares, with its program
    /// `command`.
    fn agent_context(
        &self,
        descriptor: &AgentDescriptor,
        command: Option<PathBuf>,
    ) -> Option<InstallContext>;

    /// The bytes of the data ReviewQ owns here. It reads the disk, so it blocks.
    fn data_size(&self) -> Option<u64>;

    /// The installed service's user unit.
    fn unit(&self) -> Option<&'static str>;

    /// The installation lock without waiting; `None` while an install, uninstall, start or
    /// stop holds it.
    fn try_lock(&self) -> Result<Option<InstallationLock>, Error>;

    /// The installation lock for a repair after the start, asked again for up to two minutes;
    /// `None` when it is still held then.
    fn lock_after_start(&self) -> BoxFuture<'_, Result<Option<InstallationLock>, Error>>;

    /// Returns once no install, uninstall or start holds the installation lock.
    fn wait_unlocked(&self) -> BoxFuture<'_, ()>;

    /// Starts the uninstall job, which deletes the data too when `delete_data`. A refusal
    /// shown on the page is core's `Refusal`.
    fn start_uninstall(&self, delete_data: bool) -> BoxFuture<'_, Result<(), Error>>;

    /// Puts the start socket back when it is missing or out of date.
    fn repair_start_socket(&self) -> BoxFuture<'static, ()>;

    /// Publishes the bridge locator of `endpoint` before `service.json` is written.
    fn publish_bridge(&self, endpoint: &ServiceEndpoint) -> Result<(), Error>;

    /// Removes the bridge locator of `endpoint` once the store is closed.
    fn clear_bridge(&self, endpoint: &ServiceEndpoint) -> Result<(), Error>;
}

/// The step of start-up that waits for the installer's approval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartupPermission {
    /// Recovering unfinished work.
    Recover,
    /// Starting the background jobs.
    Dispatch,
}

/// The installation lock, held until this is dropped.
pub struct InstallationLock {
    _held: Box<dyn Send + Sync>,
}

impl InstallationLock {
    pub fn new(held: impl Send + Sync + 'static) -> Self {
        Self {
            _held: Box::new(held),
        }
    }
}

/// The installation lock as an agent's repair after the start takes it.
pub(crate) struct AfterStart(pub(crate) Arc<dyn Installation>);

impl InstallLock for AfterStart {
    fn lock_after_start(&self) -> BoxFuture<'_, Result<Option<Box<dyn Send>>, InstallFailure>> {
        Box::pin(async move {
            let held = self.0.lock_after_start().await?;
            Ok(held.map(|lock| Box::new(lock) as Box<dyn Send>))
        })
    }
}
