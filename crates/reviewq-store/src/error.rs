//! The store's one error type. It describes only the store: its files, its workers and SQLite.

use std::path::{Path, PathBuf};

use reviewq_utils::WaitError;

/// A failure of the store. The unit variants print the texts a person reads today for the same
/// kinds of failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("store path {path:?}: {reason}")]
    Path { path: PathBuf, reason: &'static str },
    #[error(
        "store path {0:?}: a different ReviewQ build made this data, and this build cannot read it"
    )]
    OtherBuild(PathBuf),
    /// The data directory's lock is held, the wait for room was spent, or an index build runs.
    #[error("service is busy")]
    Busy,
    /// `close` began, a worker is gone, or a side database cannot be used yet.
    #[error("ReviewQ could not complete this request.")]
    Unavailable,
    /// A worker panicked, a lock was poisoned, or a stored value is out of range.
    #[error("internal service error")]
    Internal,
    /// Only the search index raises it: its file reached its size limit.
    #[error("payload exceeds its limit")]
    Full,
    /// Only the search index raises it: the index a build meant to extend was replaced.
    #[error("cursor expired")]
    Stale,
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    /// Whether the store is sound but its schema is another build's.
    pub fn is_other_build(&self) -> bool {
        matches!(self, Self::OtherBuild(_))
    }

    pub(crate) fn path(path: &Path, reason: &'static str) -> Self {
        Self::Path {
            path: path.into(),
            reason,
        }
    }
}

impl From<rustix::io::Errno> for Error {
    fn from(error: rustix::io::Errno) -> Self {
        std::io::Error::from(error).into()
    }
}

impl From<WaitError> for Error {
    /// The answers the wait helpers gave before they returned their own error.
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::Deadline => Self::Busy,
            WaitError::Closed => Self::Unavailable,
            WaitError::Internal => Self::Internal,
        }
    }
}
