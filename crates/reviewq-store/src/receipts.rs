//! Replay receipts: one row of `mutation_receipts` per actor, operation and submission, holding
//! the digest of the input that submission carried.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, WriteTransaction};

/// One row of `mutation_receipts`.
pub struct Receipt<'a> {
    pub actor_key: [u8; 32],
    /// Not empty: the table's `CHECK` refuses an empty operation.
    pub operation: &'a str,
    pub submission: &'a str,
    pub digest: [u8; 32],
}

/// Whether a submission was seen before, and with which input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Seen {
    New,
    Same,
    Different,
}

/// Whether this actor already sent this submission for this operation, and with which input.
pub fn seen(db: &Connection, receipt: &Receipt<'_>) -> Result<Seen, Error> {
    let previous = db
        .query_row(
            "SELECT request_digest FROM mutation_receipts WHERE actor_key=?1 AND operation=?2 AND submission_id=?3",
            params![
                receipt.actor_key.as_slice(),
                receipt.operation,
                receipt.submission
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    Ok(match previous {
        None => Seen::New,
        Some(previous) if previous == receipt.digest => Seen::Same,
        Some(_) => Seen::Different,
    })
}

/// Inserts the row. A second insert of the same key is a constraint failure.
pub fn record(tx: &WriteTransaction<'_>, receipt: &Receipt<'_>) -> Result<(), Error> {
    tx.execute(
        "INSERT INTO mutation_receipts(actor_key, operation, submission_id, request_digest)
         VALUES(?1, ?2, ?3, ?4)",
        params![
            receipt.actor_key.as_slice(),
            receipt.operation,
            receipt.submission,
            receipt.digest.as_slice()
        ],
    )?;
    Ok(())
}
