use rusqlite::Connection;

use crate::Error;
use crate::followups::ExecutingCheck;
use crate::rows::parse;
use crate::sqlite::queue::lead_for_run;

/// An executing batch whose lead's idle turn lets go of its slot, over the batch `b` and its
/// review `r`.
pub(crate) const AWAITING_IDLE: &str = "
    b.state='executing' AND b.authority_verified=1 AND b.native_turn_id IS NOT NULL
    AND (r.state='open' AND b.holds_slot=1 AND b.hold_reason='followup_native_input_required'
         OR r.state IN ('closed','merged'))";

pub(super) fn checks(db: &Connection) -> Result<Vec<ExecutingCheck>, Error> {
    let sql = format!(
        "SELECT b.batch_id,b.run_id,b.lead_session_key,coalesce(b.continuation_turn_id,b.native_turn_id)
           FROM followup_batches b JOIN reviews r USING(review_id)
           WHERE {AWAITING_IDLE} ORDER BY b.holds_slot DESC,b.latest_observed_at_ms,b.batch_id LIMIT 8"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut output = Vec::new();
    for row in rows {
        let (batch_id, run, session, turn) = row?;
        let Some(lead) = lead_for_run(db, &parse(&run)?)? else {
            continue;
        };
        if lead.session_key().as_str() != session {
            continue;
        }
        output.push(ExecutingCheck {
            batch_id,
            lead,
            turn: parse(&turn)?,
        });
    }
    Ok(output)
}
