//! Positions in a transcript file, proven by the bytes around them.

use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};

use sha2::{Digest, Sha256};

use super::locate::FileSource;
use super::reader::io_error;
use crate::Error;
use crate::transcripts::source::FilePosition;

pub fn readable_prefix(raw: &[u8]) -> Result<&str, Error> {
    match std::str::from_utf8(raw) {
        Ok(text) => Ok(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&raw[..error.valid_up_to()]).map_err(|_| Error::CursorExpired)
        }
        Err(_) => Err(Error::CursorExpired),
    }
}

pub fn file_position(file: &File, offset: u64, high_water: u64) -> Result<FilePosition, Error> {
    if offset > high_water {
        return Err(Error::CursorExpired);
    }
    let mut hash = Sha256::new();
    hash.update(offset.to_be_bytes());
    hash.update(high_water.to_be_bytes());
    for point in [offset, high_water] {
        let mut sample = [0; 2_048];
        let first = point.saturating_sub(1024);
        let end = point.saturating_add(1024).min(high_water);
        let length = (end - first) as usize;
        file.read_exact_at(&mut sample[..length], first)
            .map_err(io_error)?;
        hash.update(&sample[..length]);
    }
    Ok(FilePosition {
        offset,
        high_water,
        witness: hash.finalize().into(),
    })
}

pub fn verify_position(file: &File, position: &FilePosition, complete: u64) -> Result<(), Error> {
    if position.high_water > complete
        || !boundary(file, position.offset)?
        || file_position(file, position.offset, position.high_water)? != *position
    {
        return Err(Error::CursorExpired);
    }
    Ok(())
}

pub fn generation(source: &FileSource) -> Result<String, Error> {
    let metadata = source.file.metadata().map_err(io_error)?;
    let mut digest = Sha256::new();
    digest.update(source.session_id.as_str().as_bytes());
    digest.update(source.fingerprint);
    digest.update(metadata.dev().to_be_bytes());
    digest.update(metadata.ino().to_be_bytes());
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn boundary(file: &File, value: u64) -> Result<bool, Error> {
    if value == 0 {
        return Ok(true);
    }
    let mut byte = [0];
    file.read_exact_at(&mut byte, value - 1).map_err(io_error)?;
    Ok(byte[0] == b'\n')
}
