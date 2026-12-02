//! SQLite storage for an owner-only ReviewQ data directory.

pub use cache::{Cache, CacheConnection, CacheSpec};
pub use database::{SqliteStore, StoppedStore, StoreIdentity, WriteTransaction};
pub use error::Error;
pub use hosts::claude::watch::WATCH_TICK;
use reviewq_app::access::AppError;
pub use search_index::{IndexProof, IndexReader, IndexWriter, SearchIndex};

mod actions;
mod cache;
mod connection;
mod database;
mod decisions;
mod error;
pub mod events;
mod files;
mod followups;
mod history;
mod hosts;
mod launches;
mod ledger;
mod notifications;
mod queue;
mod refresh;
mod reports;
mod schema;
mod search_index;
mod settings;
mod workspace;

impl From<Error> for AppError {
    /// The store's failures in the answers the features give: a busy or locked database is
    /// busy, the search index's two refusals keep their kinds, and any other fault is internal.
    fn from(error: Error) -> Self {
        match error {
            Error::Busy => Self::Busy,
            Error::Unavailable => Self::Unavailable,
            Error::Full => Self::PayloadTooLarge,
            Error::Stale => Self::CursorExpired,
            Error::Sqlite(error) => error.into(),
            Error::Path { .. } | Error::OtherBuild(_) | Error::Internal | Error::Io(_) => {
                Self::Internal
            }
        }
    }
}
