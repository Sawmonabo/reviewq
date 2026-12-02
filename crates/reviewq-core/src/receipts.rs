//! Guards a submission against a replay with different input: the actor's half of the store's
//! replay receipts.

use reviewq_protocol::ids::SubmissionId;
use reviewq_store::WriteTransaction;
use reviewq_store::receipts::{self, Receipt, Seen};
use rusqlite::Connection;

use crate::Error;
use crate::actor::Actor;

/// `Ok(false)` when the submission is new, `Ok(true)` when the same input was sent before,
/// and `IdempotencyConflict` when the same submission ID came with other input.
pub(crate) fn verify_replay(
    db: &Connection,
    actor_key: &[u8; 32],
    operation: &str,
    submission: &SubmissionId,
    digest: &[u8; 32],
) -> Result<bool, Error> {
    let receipt = Receipt {
        actor_key: *actor_key,
        operation,
        submission: submission.as_str(),
        digest: *digest,
    };
    match receipts::seen(db, &receipt)? {
        Seen::New => Ok(false),
        Seen::Same => Ok(true),
        Seen::Different => Err(Error::IdempotencyConflict),
    }
}

/// Stores the receipt under the actor's key and returns the key.
pub(crate) fn record_receipt(
    tx: &WriteTransaction<'_>,
    actor: &Actor,
    operation: &str,
    submission: &SubmissionId,
    digest: &[u8; 32],
) -> Result<[u8; 32], Error> {
    let key = actor.key();
    let receipt = Receipt {
        actor_key: key,
        operation,
        submission: submission.as_str(),
        digest: *digest,
    };
    receipts::record(tx, &receipt)?;
    Ok(key)
}
