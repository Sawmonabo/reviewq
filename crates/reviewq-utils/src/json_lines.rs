//! Reading one newline-ended line of a bounded size, as JSON-lines peers write them.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

use crate::Error;

/// The next line of `reader` without its newline, holding at most `limit` bytes; at most
/// `limit + 1` bytes are read. `Ok(None)` at an end with no bytes, `TooLarge` when `limit + 1`
/// bytes hold no newline, `Unterminated` for an end after some bytes without a newline, and
/// `Io` for a read failure.
pub async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Option<Vec<u8>>, Error> {
    let mut line = Vec::new();
    let read = reader
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut line)
        .await
        .map_err(Error::Io)?;
    if read == 0 {
        return Ok(None);
    }
    if line.pop_if(|last| *last == b'\n').is_some() {
        return Ok(Some(line));
    }
    if line.len() > limit {
        return Err(Error::TooLarge);
    }
    Err(Error::Unterminated)
}
