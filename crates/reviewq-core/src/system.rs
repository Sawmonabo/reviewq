//! What the System page shows about the running ReviewQ service: its facts and the queue's
//! last successful refresh.

use reviewq_protocol::api::system::{self as dto, SystemMode};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::timestamp::Timestamp;

use crate::actor::Actor;
use crate::{Core, Error};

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

/// What the System page reads from core: the last refresh, and the page's facts.
pub struct System<'a> {
    core: &'a Core,
}

impl System<'_> {
    /// The queue's last successful refresh for the current settings revision, in Unix
    /// milliseconds, with the event head of the read. `None` when the connections or the
    /// refresh state cannot be read, such as for a source with a broken saved token.
    pub async fn last_refresh(&self, actor: Actor) -> Option<(Option<i64>, EventCursor)> {
        let active = self.core.settings().connections().await.ok()?;
        let sync = self
            .core
            .queue()
            .refresh_sync(actor, active.revision)
            .await
            .ok()?;
        Some((sync.value.last_success_at_ms, sync.cursor))
    }

    /// The System page's facts: the process's own `facts` and `mode`, the dashboard `address`
    /// and the queue's last successful refresh in Unix milliseconds, with this build's version.
    pub fn facts(
        &self,
        mode: SystemMode,
        facts: SystemFacts,
        last_refresh: Option<i64>,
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
            last_refresh_at: last_refresh.and_then(Timestamp::from_unix_milliseconds),
            start_at_login: facts.start_at_login,
        })
    }
}

impl Core {
    pub fn system(&self) -> System<'_> {
        System { core: self }
    }
}
