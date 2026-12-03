//! The key of a subagent a poll of a Codex lead discovers.

use reviewq_protocol::ids::ReportHash;
use sha2::{Digest, Sha256};

pub(crate) fn child_session_key(profile: &[u8], native_id: &str) -> String {
    let mut identity = Sha256::new();
    identity.update((profile.len() as u64).to_be_bytes());
    identity.update(profile);
    identity.update(native_id);
    let digest = ReportHash::from_sha256(identity.finalize().into());
    format!("codex-child:{digest}")
}
