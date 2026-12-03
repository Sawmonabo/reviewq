//! Turns: the record that a lead's turn finished, and the fence that keeps a held question
//! from being answered after its turn moved on.

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{InputId, TurnId};
use reviewq_store::WriteTransaction;
use rusqlite::params;

use crate::providers::agents::services::QuestionCallbacks;
use crate::sessions::identity::LeadTarget;
use crate::sessions::linking::ensure_lead;
use crate::sessions::presence::set_permission_pending;
use crate::{Core, Error};

#[derive(Clone, Eq, PartialEq)]
pub struct HeldQuestion {
    pub generation: String,
    pub turn: TurnId,
    pub assistant: InputId,
    pub call: InputId,
}

#[derive(Clone)]
pub struct TurnResult {
    pub turn: TurnId,
    pub generation: String,
    pub normal: bool,
}

impl QuestionCallbacks for Core {
    fn fence_claude_question(
        &self,
        lead: LeadTarget,
        address: HeldQuestion,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let verify = move |db: &rusqlite::Connection| -> Result<LeadTarget, Error> {
                ensure_lead(db, &lead)?;
                let active: bool = db.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM session_presence c JOIN sessions s USING(session_key)
                     WHERE c.session_key=?1 AND c.generation=?2 AND c.turn_id=?3
                       AND reviewq_presence_live(c.seen_at_ms) AND s.state IN ('working','blocked')
                       AND NOT EXISTS(SELECT 1 FROM session_turns t WHERE t.session_key=c.session_key AND t.turn_id=c.turn_id))",
                )?.query_row(params![
                    lead.session_key().as_str(), address.generation, address.turn.as_str(),
                ], |row| row.get(0))?;
                if !active {
                    return Err(Error::StaleRevision);
                }
                Ok(lead)
            };
            if invalidate {
                self.store()
                    .write(move |tx| {
                        let lead = verify(tx)?;
                        crate::events::record(
                            tx,
                            &[ResourceKey::Session(Some(lead.session_key().clone()))],
                        )?;
                        Ok(())
                    })
                    .await
            } else {
                self.store().read(move |db| verify(db).map(|_| ())).await
            }
        })
    }
}

pub(in crate::sessions) fn record_turn(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    result: TurnResult,
) -> Result<(), Error> {
    let db = &**tx;
    ensure_lead(db, lead)?;
    let key = lead.session_key().as_str();
    let id = result.turn.as_str();
    let live: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_presence WHERE session_key=?1 AND turn_id=?2 AND generation=?3)",
        params![key,id,result.generation], |row| row.get(0),
    )?;
    if !live {
        return Err(Error::Conflict);
    }
    let written = db.execute(
        "INSERT INTO session_turns(session_key,turn_id,generation,normal)
         VALUES(?1,?2,?3,?4)
         ON CONFLICT(session_key,turn_id) DO NOTHING",
        params![key, id, result.generation, result.normal],
    )?;
    if written == 0 {
        let same: bool = db.query_row(
            "SELECT generation=?3 AND normal=?4
             FROM session_turns WHERE session_key=?1 AND turn_id=?2",
            params![key, id, result.generation, result.normal],
            |row| row.get(0),
        )?;
        if !same {
            return Err(Error::Conflict);
        }
    }
    // The turn's permission prompt ends with it, bound or not: a prompt stored unbound while
    // the presence was unknown and the turn ended belonged to this turn or an earlier one. The
    // presence holds this turn and generation, as read above.
    db.execute(
        "UPDATE claude_plugin_sessions SET permission_turn_id=NULL, permission_unbound=0
         WHERE session_key=?1 AND (permission_turn_id IS NOT NULL OR permission_unbound=1)",
        [key],
    )?;
    set_permission_pending(db, key, false)?;
    Ok(())
}
