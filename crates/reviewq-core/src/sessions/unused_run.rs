//! Removing a run that registration wrote for a launch whose first turn never reached the
//! agent, when nothing else holds it.

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::RunId;
use reviewq_store::WriteTransaction;

use crate::Error;

/// Removes the run `run`, its sessions and their metadata, unless another row holds the run or
/// a session of it: then it stays, as a run of its review. Says whether it was removed.
pub(crate) fn remove_unused_run(tx: &mut WriteTransaction<'_>, run: &RunId) -> Result<bool, Error> {
    tx.execute_batch("SAVEPOINT unused_run")?;
    let removed = tx
        .execute("DELETE FROM sessions WHERE run_id=?1", [run.as_str()])
        .and_then(|_| tx.execute("DELETE FROM runs WHERE run_id=?1", [run.as_str()]));
    match removed {
        Ok(_) => {
            tx.execute_batch("RELEASE unused_run")?;
            crate::events::record(tx, &[ResourceKey::Run(Some(run.clone()))])?;
            Ok(true)
        }
        // A row that points at the run or one of its sessions keeps it.
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            tx.execute_batch("ROLLBACK TO unused_run; RELEASE unused_run")?;
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}
