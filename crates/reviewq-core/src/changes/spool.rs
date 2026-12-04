//! The rows a read keeps that may outgrow memory: up to 2 MiB in memory, then in one private
//! scratch file reserved in the shared scratch budget. Rows are kept as JSON lines and read back
//! in the order they were kept.

use std::fmt;
use std::io::{self, BufReader, Read};
use std::marker::PhantomData;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::leases::{MAX_FILE_BYTES, MEMORY_LIMIT, ScratchFile};
use crate::Error;

/// How much a spool that writes to its file gathers in memory between writes.
const WRITE_BYTES: usize = 64 * 1024;

/// Kept rows of `T`, in memory or in a reserved scratch file.
pub struct Spool<T> {
    data_dir: PathBuf,
    /// The rows not yet in the file, or every row while there is no file.
    memory: Vec<u8>,
    file: Option<ScratchFile>,
    /// The bytes in the file.
    written: usize,
    rows: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for Spool<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Spool")
            .field("bytes", &(self.written + self.memory.len()))
            .field("file", &self.file.is_some())
            .finish()
    }
}

impl<T: Serialize + DeserializeOwned> Spool<T> {
    /// An empty spool whose file, when it needs one, is made in `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            memory: Vec::new(),
            file: None,
            written: 0,
            rows: PhantomData,
        }
    }

    /// Keeps `row` after the others. Past 2 MiB the rows move to a scratch file; when none can
    /// be made, or the file would pass its reserved size, the read is too large to keep.
    pub fn push(&mut self, row: &T) -> Result<(), Error> {
        serde_json::to_writer(&mut self.memory, row).map_err(|_| Error::Internal)?;
        self.memory.push(b'\n');
        if self.file.is_none() && self.memory.len() <= MEMORY_LIMIT {
            return Ok(());
        }
        if self.written + self.memory.len() > MAX_FILE_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => self
                .file
                .insert(ScratchFile::create(&self.data_dir, None).ok_or(Error::PayloadTooLarge)?),
        };
        if self.memory.len() >= WRITE_BYTES {
            file.file
                .write_all_at(&self.memory, self.written as u64)
                .map_err(|_| Error::Internal)?;
            self.written += self.memory.len();
            self.memory.clear();
        }
        Ok(())
    }

    /// The kept rows, in order, borrowed.
    pub fn rows(&self) -> impl Iterator<Item = io::Result<T>> + '_ {
        let file: Box<dyn Read + '_> = match &self.file {
            Some(file) => Box::new(FileRows {
                file,
                at: 0,
                end: self.written as u64,
            }),
            None => Box::new(io::empty()),
        };
        decoded(file.chain(self.memory.as_slice()))
    }

    /// The kept rows, in order. The scratch file and its reservation go when the rows are
    /// dropped.
    pub fn into_rows(self) -> impl Iterator<Item = io::Result<T>> + Send + 'static
    where
        T: Send + 'static,
    {
        let tail = io::Cursor::new(self.memory);
        let rows: Box<dyn Read + Send> = match self.file {
            Some(file) => Box::new(
                FileRows {
                    file,
                    at: 0,
                    end: self.written as u64,
                }
                .chain(tail),
            ),
            None => Box::new(tail),
        };
        decoded(rows)
    }
}

/// The part of a spool's file written so far.
struct FileRows<F> {
    file: F,
    at: u64,
    end: u64,
}

impl<F: std::borrow::Borrow<ScratchFile>> Read for FileRows<F> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.end - self.at).unwrap_or(usize::MAX);
        let length = bytes.len().min(left);
        let read = self
            .file
            .borrow()
            .file
            .read_at(&mut bytes[..length], self.at)?;
        self.at += read as u64;
        Ok(read)
    }
}

/// The rows of `bytes`, one JSON value each.
fn decoded<'a, T: DeserializeOwned + 'a>(
    bytes: impl Read + 'a,
) -> impl Iterator<Item = io::Result<T>> + 'a {
    serde_json::Deserializer::from_reader(BufReader::new(bytes))
        .into_iter::<T>()
        .map(|row| row.map_err(io::Error::other))
}
