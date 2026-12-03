//! Completing a recovery episode when the turn it followed finishes.

use reviewq_protocol::ids::TurnId;
use reviewq_store::WriteTransaction;
use rusqlite::params;

use crate::Error;
use crate::providers::agents::identity::LeadTarget;
use crate::sessions::recovery::emit;

pub(crate) fn complete_turn(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    turn: &TurnId,
) -> Result<(), Error> {
    let changed=tx.execute(
        "UPDATE recovery_episodes SET state='complete',reason=NULL,due_at_ms=NULL,revision=revision+1
         WHERE run_id=?1 AND lead_session_key=?2 AND (failed_turn_id=?3 OR resumed_turn_id=?3)
           AND state IN ('waiting','disabled','queued','started')",
        params![lead.run_id().as_str(),lead.session_key().as_str(),turn.as_str()],
    )?;
    if changed != 0 {
        emit(tx, lead)?;
    }
    Ok(())
}
