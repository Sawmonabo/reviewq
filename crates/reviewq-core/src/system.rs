//! Control of the running ReviewQ service from its System page: what is running, whether it
//! starts at login, quitting it and handing off its uninstall.

use std::fmt::{self, Display, Formatter};

use futures_util::future::BoxFuture;
use reviewq_protocol::api::system::{self as dto, SystemMode};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::timestamp::Timestamp;

use crate::Error;

/// What only the running process knows about itself, apart from its mode. The System page's
/// reply adds the version, the dashboard address and the last refresh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemFacts {
    /// The data folder for display, with the home folder shortened to `~`.
    pub data_folder: String,
    /// The total size of the data an uninstall with "delete my data" removes, or `None` when a
    /// size cannot be read.
    pub data_bytes: Option<u64>,
    /// Whether the service starts at login, read from systemd. `None` unless installed.
    pub start_at_login: Option<bool>,
}

/// Why a System page change was refused before anything changed. Its text is the sentence the
/// page shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SystemRefusal {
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

/// The running service's own controls. Each change is refused with `SystemRefusal` unless the
/// process is the installed service and no install holds the install lock.
pub trait SystemControl: Send + Sync {
    /// How this process was started; it never changes while it runs.
    fn mode(&self) -> SystemMode;

    fn facts(&self) -> BoxFuture<'_, Result<SystemFacts, Error>>;

    /// Turns starting at login on or off without starting or stopping the service, and returns
    /// the state read back from systemd.
    fn set_start_at_login(
        &self,
        enabled: bool,
    ) -> BoxFuture<'_, Result<Result<bool, SystemRefusal>, Error>>;

    /// Stops the service: it finishes its open replies, this one included, then exits.
    fn quit(&self) -> BoxFuture<'_, Result<Result<(), SystemRefusal>, Error>>;

    /// Checks that an uninstall can run, then starts it as a job outside the service, which
    /// it stops.
    fn uninstall(
        &self,
        delete_data: bool,
    ) -> BoxFuture<'_, Result<Result<(), SystemRefusal>, Error>>;
}

/// The System page's facts: the process's own `facts` and `mode`, the dashboard `address` and
/// the queue's last successful refresh, with this build's version.
pub fn facts(
    mode: SystemMode,
    facts: SystemFacts,
    last_refresh_at: Option<Timestamp>,
    address: String,
) -> Result<dto::SystemFacts, Error> {
    Ok(dto::SystemFacts {
        version: env!("CARGO_PKG_VERSION").into(),
        mode,
        address,
        data_folder: facts.data_folder,
        data_bytes: facts
            .data_bytes
            .map(|bytes| SafeCount::new(bytes).ok_or(Error::Internal))
            .transpose()?,
        last_refresh_at,
        start_at_login: facts.start_at_login,
    })
}
