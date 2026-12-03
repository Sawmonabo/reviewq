//! ReviewQ's installation: the install record, installing and uninstalling a release, the
//! files and units it writes, and building a release folder.

pub(crate) use managed::{Managed, Unmanaged};
pub(crate) use retention::PREVIOUS_ASSETS;

pub(crate) mod activate;
mod agents;
pub(crate) mod bridge;
pub(crate) mod build;
pub(crate) mod bundle;
mod files;
pub(crate) mod folders;
pub(crate) mod journal;
mod managed;
mod owned_data;
mod retention;
pub(crate) mod start_socket;
pub(crate) mod uninstall;
pub(crate) mod unit;
mod windows;

pub(crate) type Failure = Box<dyn std::error::Error + Send + Sync>;
