//! SHA-256 of bytes, of a reader, and of length-framed fields.

use std::io::{self, Read};

use sha2::{Digest, Sha256};

/// How much of a reader is hashed at a time.
const CHUNK: usize = 32 * 1024;

/// The SHA-256 digest of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The SHA-256 digest of everything `reader` holds, read 32 KiB at a time.
pub fn sha256_reader(reader: &mut impl Read) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut chunk = [0; CHUNK];
    loop {
        let consumed = reader.read(&mut chunk)?;
        if consumed == 0 {
            break;
        }
        Digest::update(&mut digest, &chunk[..consumed]);
    }
    Ok(digest.finalize().into())
}

/// Adds one field to `digest`: its length as a big-endian `u64`, then its bytes, so no two
/// lists of fields hash alike by moving bytes from one field to the next.
pub fn update_framed(digest: &mut impl sha2::digest::Update, bytes: &[u8]) {
    digest.update(&(bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}
