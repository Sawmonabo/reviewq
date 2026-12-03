//! The System page's controls for this process. Starting at login, Quit and Uninstall exist
//! only in the installed service, and each is refused while an install, update, uninstall,
//! start or stop holds the installation lock.

use std::fmt::{self, Display, Formatter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::installer::files::Refusal;
use reviewq_core::system::SystemFacts;
use reviewq_platform::systemd;
use reviewq_protocol::api::system::SystemMode;
use reviewq_utils::text::with_full_stop;
use tokio::sync::watch;

use crate::installation::{Installation, InstallationLock};

/// How long Quit waits for ReviewQ's own stop signal once systemd has been asked.
const STOP_SIGNAL: Duration = Duration::from_secs(2);

pub(crate) struct System {
    mode: SystemMode,
    installation: Arc<dyn Installation>,
    data_folder: String,
    /// The service's own shutdown, which SIGTERM also trips.
    shutdown: watch::Sender<bool>,
}

impl System {
    /// The controls for a server on `data_dir` in `installation`; `shutdown` stops the server.
    pub(crate) fn new(
        data_dir: &Path,
        installation: Arc<dyn Installation>,
        shutdown: watch::Sender<bool>,
    ) -> Self {
        Self {
            mode: installation.mode(),
            installation,
            data_folder: display(data_dir),
            shutdown,
        }
    }

    /// The installed service's unit under the installation lock, or why the change is
    /// refused.
    fn hold(&self) -> Result<Result<(&'static str, InstallationLock), SystemRefusal>, Error> {
        let Some(unit) = self.installation.unit() else {
            return Ok(Err(SystemRefusal::NotInstalled));
        };
        match self.installation.try_lock().map_err(failed)? {
            Some(lock) => Ok(Ok((unit, lock))),
            None => Ok(Err(SystemRefusal::InstallRunning)),
        }
    }
}

/// The running service's own controls. Each change is refused with `SystemRefusal` unless the
/// process is the installed service and no install holds the install lock.
impl System {
    /// How this process was started; it never changes while it runs.
    pub(crate) fn mode(&self) -> SystemMode {
        self.mode
    }

    pub(crate) fn facts(&self) -> BoxFuture<'_, Result<SystemFacts, Error>> {
        Box::pin(async move {
            let installation = self.installation.clone();
            let data_bytes = tokio::task::spawn_blocking(move || installation.data_size())
                .await
                .ok()
                .flatten();
            let start_at_login = match self.installation.unit() {
                Some(unit) => systemd::unit_state(unit)
                    .await
                    .ok()
                    .map(|(enabled, _)| enabled),
                None => None,
            };
            Ok(SystemFacts {
                data_folder: self.data_folder.clone(),
                data_bytes,
                start_at_login,
            })
        })
    }

    /// Turns starting at login on or off without starting or stopping the service, and returns
    /// the state read back from systemd.
    pub(crate) fn set_start_at_login(
        &self,
        enabled: bool,
    ) -> BoxFuture<'_, Result<Result<bool, SystemRefusal>, Error>> {
        Box::pin(async move {
            let (unit, _lock) = match self.hold()? {
                Ok(held) => held,
                Err(refusal) => return Ok(Err(refusal)),
            };
            systemd::control(if enabled { "enable" } else { "disable" }, unit)
                .await
                .map_err(|error| failed(error.into()))?;
            Ok(Ok(systemd::unit_state(unit)
                .await
                .map_err(|error| failed(error.into()))?
                .0))
        })
    }

    /// Stops the service: it finishes its open replies, this one included, then exits.
    pub(crate) fn quit(&self) -> BoxFuture<'_, Result<Result<(), SystemRefusal>, Error>> {
        Box::pin(async move {
            let (unit, lock) = match self.hold()? {
                Ok(held) => held,
                Err(refusal) => return Ok(Err(refusal)),
            };
            // Its own task: a browser that closes the connection drops this reply, and must
            // not drop the stop with it.
            tokio::spawn(stop(self.shutdown.clone(), unit, lock));
            Ok(Ok(()))
        })
    }

    /// Checks that an uninstall can run, then starts it as a job outside the service, which
    /// it stops.
    pub(crate) fn uninstall(
        &self,
        delete_data: bool,
    ) -> BoxFuture<'_, Result<Result<(), SystemRefusal>, Error>> {
        Box::pin(async move {
            let lock = match self.hold()? {
                Ok((_, lock)) => lock,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let started = self.installation.start_uninstall(delete_data).await;
            drop(lock);
            match started {
                Ok(()) => Ok(Ok(())),
                // Only a refusal's sentence reaches the page; anything else is logged.
                Err(error) => match error.downcast::<Refusal>() {
                    Ok(refusal) => Ok(Err(SystemRefusal::Blocked(refusal.0))),
                    Err(error) => Err(failed(error)),
                },
            }
        })
    }
}

/// Why a System page change was refused before anything changed. Its text is the sentence the
/// page shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SystemRefusal {
    /// The process is not the installed service.
    NotInstalled,
    /// An install, update or uninstall holds the install lock.
    InstallRunning,
    /// An uninstall check failed; the text says what to do.
    Blocked(String),
}

impl Display for SystemRefusal {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::NotInstalled => "Available in the installed app.",
            Self::InstallRunning => {
                "An install or uninstall is running. Try again when it finishes."
            }
            Self::Blocked(message) => message,
        })
    }
}

/// Quit's stop, under the installation lock. systemd makes it, so a start asked for while
/// ReviewQ shuts down is queued behind it. The stop signals every process in the service, the
/// command that asked included, so that command can die before it exits; ReviewQ's own stop
/// signal is what shows the stop is under way. Without that signal, because systemd could
/// not be asked or does not run this process, ReviewQ exits by itself with status 0, which
/// `Restart=on-failure` leaves stopped.
async fn stop(shutdown: watch::Sender<bool>, unit: &str, lock: InstallationLock) {
    let mut stopping = shutdown.subscribe();
    let asked = tokio::select! {
        asked = systemd::stop_without_waiting(unit) => asked,
        () = signalled(&mut stopping) => Ok(()),
    };
    if tokio::time::timeout(STOP_SIGNAL, signalled(&mut stopping))
        .await
        .is_err()
    {
        match asked {
            Ok(()) => eprintln!("systemd sent ReviewQ no stop signal, so it is exiting itself."),
            Err(error) => eprintln!(
                "ReviewQ could not ask systemd to stop it and is exiting itself. {}",
                with_full_stop(&error.to_string())
            ),
        }
        shutdown.send_replace(true);
    }
    drop(lock);
}

/// Resolves once the service's shutdown has been tripped.
async fn signalled(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// Logs a lifecycle failure and reports it as the internal error it is.
fn failed(error: crate::Error) -> Error {
    eprintln!(
        "ReviewQ could not complete a System page change. {}",
        with_full_stop(&error.to_string())
    );
    Error::Internal
}

/// `path` for display, with the home folder shortened to `~`.
fn display(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home
        .as_deref()
        .and_then(|home| path.strip_prefix(home).ok())
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
