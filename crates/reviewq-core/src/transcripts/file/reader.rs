//! Reading a transcript file's lines in bounded blocks, stopping when the caller leaves.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Cancel;
use crate::Error;

const BLOCK: usize = 32 * 1024;
/// The most rows one read walks.
pub const MAX_RECORDS: usize = 100_000;
/// The most bytes one read scans.
pub const READ_BUDGET: u64 = 512 * 1024 * 1024;

/// How a bounded walk back through a file ended. `at` is the start of the last row it read:
/// what it looks for, when it exists, lies before `at`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WalkBack<T> {
    Found(T),
    /// The walk reached the file's start.
    NotFound,
    /// The walk read its most rows.
    StepsUsed {
        at: u64,
    },
    /// The walk read its most bytes.
    OutOfBudget {
        at: u64,
    },
}

/// Reuse a file byte buffer between adjacent short records without retaining decoded bodies.
pub struct Lines<'a> {
    file: &'a File,
    cancel: &'a AtomicBool,
    buffer: [u8; BLOCK],
    at: u64,
    length: usize,
}

impl<'a> Lines<'a> {
    pub fn new(file: &'a File, cancel: &'a AtomicBool) -> Self {
        Self {
            file,
            cancel,
            buffer: [0; BLOCK],
            at: 0,
            length: 0,
        }
    }

    pub fn next(&mut self, mut start: u64, end: u64, budget: &mut u64) -> Result<u64, Error> {
        while start < end {
            let limit = block_size(end - start, budget, self.cancel)?;
            if !self.contains(start) {
                self.load(start, limit)?;
            }
            let index = (start - self.at) as usize;
            let bytes = &self.buffer[index..self.length.min(index + limit)];
            if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
                let step = newline as u64 + 1;
                *budget -= step;
                return Ok(start + step);
            }
            let read = bytes.len() as u64;
            *budget -= read;
            start += read;
        }
        Ok(end)
    }

    pub fn previous(&mut self, mut end: u64, budget: &mut u64) -> Result<u64, Error> {
        while end != 0 {
            let limit = block_size(end, budget, self.cancel)?;
            if !self.contains(end - 1) {
                self.load(end - limit as u64, limit)?;
            }
            let after = (end - self.at) as usize;
            let start = after.saturating_sub(limit);
            let bytes = &self.buffer[start..after];
            let read = bytes.len() as u64;
            if let Some(newline) = bytes.iter().rposition(|byte| *byte == b'\n') {
                let step = read - newline as u64 - 1;
                *budget -= step + 1;
                return Ok(end - step);
            }
            *budget -= read;
            end -= read;
        }
        Ok(0)
    }

    pub fn input(&self, start: u64, end: u64) -> impl Read + '_ {
        if self.contains(start) && end <= self.at + self.length as u64 {
            Input::Buffered {
                bytes: &self.buffer[(start - self.at) as usize..(end - self.at) as usize],
                cancel: self.cancel,
            }
        } else {
            Input::File(FileInput::new(self.file, start, end, self.cancel))
        }
    }

    fn contains(&self, byte: u64) -> bool {
        byte >= self.at && byte - self.at < self.length as u64
    }

    fn load(&mut self, at: u64, length: usize) -> Result<(), Error> {
        self.file
            .read_exact_at(&mut self.buffer[..length], at)
            .map_err(io_error)?;
        self.at = at;
        self.length = length;
        Ok(())
    }
}

enum Input<'a> {
    Buffered {
        bytes: &'a [u8],
        cancel: &'a AtomicBool,
    },
    File(FileInput<'a>),
}
impl Read for Input<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Buffered { bytes, cancel } => {
                Cancel::check_io(cancel)?;
                bytes.read(buffer)
            }
            Self::File(file) => file.read(buffer),
        }
    }
}

struct FileInput<'a> {
    bytes: BufReader<FileRange<'a>>,
    cancel: &'a AtomicBool,
}

impl<'a> FileInput<'a> {
    fn new(file: &'a File, start: u64, end: u64, cancel: &'a AtomicBool) -> Self {
        // Struson does not buffer its underlying reader. Amortize its small reads
        // without buffering the whole file record or passing its signed end.
        let capacity = (end - start).min(8 * 1024) as usize;
        Self {
            bytes: BufReader::with_capacity(
                capacity,
                FileRange {
                    file,
                    offset: start,
                    end,
                },
            ),
            cancel,
        }
    }
}

impl Read for FileInput<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        Cancel::check_io(self.cancel)?;
        self.bytes.read(output)
    }
}

struct FileRange<'a> {
    file: &'a File,
    offset: u64,
    end: u64,
}

impl Read for FileRange<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let limit = (self.end - self.offset).min(output.len() as u64) as usize;
        if limit == 0 {
            return Ok(0);
        }
        let amount = self.file.read_at(&mut output[..limit], self.offset)?;
        if amount == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.offset += amount as u64;
        Ok(amount)
    }
}

pub fn next_line(
    file: &File,
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
) -> Result<u64, Error> {
    let mut offset = start;
    let mut block = [0; BLOCK];
    while offset < end {
        let length = block_size(end - offset, budget, cancelled)?;
        let read = &mut block[..length];
        file.read_exact_at(read, offset).map_err(io_error)?;
        if let Some(index) = read.iter().position(|byte| *byte == b'\n') {
            *budget -= index as u64 + 1;
            return Ok(offset + index as u64 + 1);
        }
        *budget -= length as u64;
        offset += length as u64;
    }
    Ok(end)
}

pub fn end_of_line(
    file: &File,
    mut end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
) -> Result<u64, Error> {
    let mut block = [0; BLOCK];
    while end > 0 {
        let length = block_size(end, budget, cancelled)?;
        let start = end - length as u64;
        let read = &mut block[..length];
        file.read_exact_at(read, start).map_err(io_error)?;
        if let Some(index) = read.iter().rposition(|byte| *byte == b'\n') {
            *budget -= (length - index) as u64;
            return Ok(start + index as u64 + 1);
        }
        *budget -= length as u64;
        end = start;
    }
    Ok(0)
}

pub fn input<'a>(file: &'a File, start: u64, end: u64, cancel: &'a AtomicBool) -> impl Read + 'a {
    FileInput::new(file, start, end, cancel)
}

pub fn io_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        io::ErrorKind::PermissionDenied => Error::Forbidden,
        io::ErrorKind::UnexpectedEof => Error::CursorExpired,
        _ => Error::Unavailable,
    }
}

fn block_size(remaining: u64, budget: &mut u64, cancelled: &AtomicBool) -> Result<usize, Error> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(Error::Unavailable);
    }
    let length = remaining.min(*budget).min(BLOCK as u64);
    if length == 0 {
        return Err(Error::PayloadTooLarge);
    }
    Ok(length as usize)
}

#[cfg(test)]
mod input_tests {
    use std::io::{Read, Write};

    use super::{AtomicBool, FileInput, Ordering};

    #[test]
    fn stops_at_the_record_end_and_checks_cancel_before_serving_buffered_bytes() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"before record after").unwrap();
        let cancel = AtomicBool::new(false);
        let mut selected = FileInput::new(&file, 7, 13, &cancel);
        let mut first = [0];
        selected.read_exact(&mut first).unwrap();
        assert_eq!(first, [b'r']);
        cancel.store(true, Ordering::Relaxed);
        assert!(selected.read_exact(&mut first).is_err());

        let running = AtomicBool::new(false);
        let mut record = Vec::new();
        FileInput::new(&file, 7, 13, &running)
            .read_to_end(&mut record)
            .unwrap();
        assert_eq!(record, b"record");
    }
}
