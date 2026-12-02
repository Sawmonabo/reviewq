use futures_util::future::BoxFuture;
use reviewq_core::Error;

mod index;
mod window;

pub(super) use index::{CHECKPOINT_BYTES, IndexBuilder, SourceIndex};

// Include the preceding checkpoint plus the maximum UTF-8 boundary lookbehind.
pub(super) const SEEK_BEHIND_BYTES: usize = CHECKPOINT_BYTES + 4;

pub(super) trait SourceRead: Send {
    fn read(&mut self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>>;
}
