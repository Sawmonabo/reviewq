//! The signed control requests and replies between the command line and the service: the
//! header names, the request and reply proofs and the bridge credential's values.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use reviewq_core::Error;
use sha2::{Digest, Sha256};

use super::ControlEndpoint;

pub(crate) const MAX_CONTROL_AGE: u64 = 15;
pub(crate) const INSTANCE: &str = "x-reviewq-instance";
const NONCE: &str = "x-reviewq-nonce";
const ISSUED: &str = "x-reviewq-issued";
pub(crate) const PROOF: &str = "x-reviewq-control";
pub(crate) const BRIDGE: &str = "x-reviewq-bridge";

type HmacSha256 = Hmac<Sha256>;

pub struct ControlRequest<'a> {
    pub headers: HeaderMap,
    method: &'a str,
    target: &'a str,
    nonce: [u8; 32],
    issued: u64,
}

impl ControlRequest<'_> {
    pub(crate) fn nonce(&self) -> [u8; 32] {
        self.nonce
    }
}

impl ControlEndpoint {
    pub fn sign<'a>(
        &self,
        method: &'a str,
        target: &'a str,
        body: &[u8],
    ) -> Result<ControlRequest<'a>, Error> {
        let nonce = random()?;
        let issued = unix_seconds()?;
        let mac = self.message_mac(b"request", method, target, &nonce, issued, 0, body);
        let mut headers = HeaderMap::new();
        put(&mut headers, INSTANCE, &self.instance)?;
        put(&mut headers, NONCE, &URL_SAFE_NO_PAD.encode(nonce))?;
        put(&mut headers, ISSUED, &issued.to_string())?;
        put(
            &mut headers,
            PROOF,
            &URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
        )?;
        Ok(ControlRequest {
            headers,
            method,
            target,
            nonce,
            issued,
        })
    }

    pub fn verify_response(
        &self,
        request: &ControlRequest<'_>,
        status: u16,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<(), Error> {
        if value(headers, INSTANCE) != Some(self.instance()) {
            return Err(Error::Unauthorized);
        }
        let proof = value(headers, PROOF)
            .and_then(decode)
            .ok_or(Error::Unauthorized)?;
        self.message_mac(
            b"response",
            request.method,
            request.target,
            &request.nonce,
            request.issued,
            status,
            body,
        )
        .verify_slice(&proof)
        .map_err(|_| Error::Unauthorized)
    }

    pub(crate) fn verify_request<'a>(
        &self,
        method: &'a str,
        target: &'a str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<ControlRequest<'a>, Error> {
        if value(headers, INSTANCE) != Some(&self.instance) {
            return Err(Error::Unauthorized);
        }
        let nonce = value(headers, NONCE)
            .and_then(decode)
            .ok_or(Error::Unauthorized)?;
        let issued: u64 = value(headers, ISSUED)
            .and_then(|raw| raw.parse().ok())
            .ok_or(Error::Unauthorized)?;
        let proof = value(headers, PROOF)
            .and_then(decode)
            .ok_or(Error::Unauthorized)?;
        if unix_seconds()?.abs_diff(issued) > MAX_CONTROL_AGE {
            return Err(Error::Unauthorized);
        }
        self.message_mac(b"request", method, target, &nonce, issued, 0, body)
            .verify_slice(&proof)
            .map_err(|_| Error::Unauthorized)?;
        Ok(ControlRequest {
            headers: HeaderMap::new(),
            method,
            target,
            nonce,
            issued,
        })
    }

    pub(crate) fn response_proof(
        &self,
        request: &ControlRequest<'_>,
        status: u16,
        headers: &mut HeaderMap,
        body: &[u8],
    ) -> Result<(), Error> {
        put(headers, INSTANCE, &self.instance)?;
        let mac = self.message_mac(
            b"response",
            request.method,
            request.target,
            &request.nonce,
            request.issued,
            status,
            body,
        );
        put(
            headers,
            PROOF,
            &URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn message_mac(
        &self,
        direction: &[u8],
        method: &str,
        target: &str,
        nonce: &[u8],
        issued: u64,
        status: u16,
        body: &[u8],
    ) -> HmacSha256 {
        let mut mac =
            HmacSha256::new_from_slice(&self.control_key).expect("HMAC accepts every key length");
        let digest = Sha256::digest(body);
        for field in [
            b"reviewq-control-v1",
            direction,
            self.instance.as_bytes(),
            method.as_bytes(),
            target.as_bytes(),
            nonce,
            &issued.to_be_bytes(),
            &status.to_be_bytes(),
            digest.as_slice(),
        ] {
            mac.update(&(field.len() as u64).to_be_bytes());
            mac.update(field);
        }
        mac
    }
}

pub(crate) fn random() -> Result<[u8; 32], Error> {
    let mut token = [0_u8; 32];
    getrandom::fill(&mut token).map_err(|_| Error::Internal)?;
    Ok(token)
}

pub(crate) fn decode(raw: &str) -> Option<[u8; 32]> {
    if raw.len() != 43 {
        return None;
    }
    let mut result = [0_u8; 32];
    (URL_SAFE_NO_PAD.decode_slice(raw, &mut result).ok()? == 32).then_some(result)
}

pub(crate) fn put(headers: &mut HeaderMap, name: &'static str, raw: &str) -> Result<(), Error> {
    let mut header = HeaderValue::from_str(raw).map_err(|_| Error::Internal)?;
    if name == PROOF {
        header.set_sensitive(true);
    }
    headers.insert(name, header);
    Ok(())
}

pub(crate) fn value<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn unix_seconds() -> Result<u64, Error> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Internal)?
        .as_secs())
}
