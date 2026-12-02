//! Sealing page cursors: a position signed under this process's cursor key, so no caller can
//! forge one and none outlives a restart.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;

use crate::{Core, Error};

/// The most text a sealed cursor may hold.
const LONGEST_CURSOR: usize = 8192;

type HmacSha256 = Hmac<Sha256>;

impl Core {
    /// Seals `position` for the caller's fixed `scope`, such as `b"reviewq-changes-files-v1"`.
    pub fn encode_cursor<T: Serialize>(&self, scope: &[u8], position: &T) -> Result<String, Error> {
        seal(&self.0.cursor_key, scope, position)
    }

    /// Opens a cursor sealed for the same `scope` by this process.
    pub fn decode_cursor<T: DeserializeOwned>(&self, scope: &[u8], text: &str) -> Result<T, Error> {
        open(&self.0.cursor_key, scope, text)
    }
}

/// Base64url without padding of the position's JSON followed by
/// `HMAC-SHA256(key, scope ++ json)`. A position that does not serialise is `Internal`.
fn seal<T: Serialize>(key: &[u8; 32], scope: &[u8], position: &T) -> Result<String, Error> {
    let mut bytes = serde_json::to_vec(position).map_err(|_| Error::Internal)?;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts every key length");
    mac.update(scope);
    mac.update(&bytes);
    bytes.extend_from_slice(&mac.finalize().into_bytes());
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The reverse of `seal`. Text that is too long, not base64url, shorter than the tag, signed
/// for another scope or key, or not the position's JSON is `CursorExpired`.
fn open<T: DeserializeOwned>(key: &[u8; 32], scope: &[u8], text: &str) -> Result<T, Error> {
    if text.len() > LONGEST_CURSOR {
        return Err(Error::CursorExpired);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| Error::CursorExpired)?;
    let (data, proof) = bytes
        .split_at_checked(bytes.len().checked_sub(32).ok_or(Error::CursorExpired)?)
        .ok_or(Error::CursorExpired)?;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts every key length");
    mac.update(scope);
    mac.update(data);
    mac.verify_slice(proof).map_err(|_| Error::CursorExpired)?;
    serde_json::from_slice(data).map_err(|_| Error::CursorExpired)
}
