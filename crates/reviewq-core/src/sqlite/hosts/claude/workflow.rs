use reviewq_protocol::ids::TurnId;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::actor::Actor;
use crate::rows::parse;
use crate::sessions::identity::LeadTarget;
use crate::sessions::linking::ensure_lead;
use crate::sessions::polling::fresh;
use crate::sessions::{ClaudeWorkflowContext, TurnResult};
use crate::transcripts::session;

pub(crate) fn context(
    db: &Connection,
    lead: LeadTarget,
    turn: Option<TurnId>,
) -> Result<ClaudeWorkflowContext, Error> {
    ensure_lead(db, &lead)?;
    let session = session::load(
        db,
        &Actor::agent_session(lead.binding().identity().clone()),
        lead.run_id().clone(),
        lead.session_key().clone(),
    )?;
    let key = lead.session_key().as_str();
    let live = db
        .query_row(
            "SELECT p.generation, p.turn_id,
           CASE WHEN s.state='working' AND p.turn_id=p.latest_user_turn_id
                     AND (c.latest_prompt_manual=1 OR EXISTS (
                           SELECT 1 FROM messages m WHERE m.session_key=p.session_key AND m.run_id=s.run_id
                             AND m.agent_turn_id=p.latest_user_turn_id AND m.agent_input_id=p.latest_user_item_id
                             AND m.state='started' AND m.actor_key IS NOT NULL AND m.purpose IN ('user','report_feedback')
                     )) THEN p.latest_user_item_id END,
           coalesce(s.state='working',0),
           coalesce(s.state='idle' AND s.questions_pending=0 AND c.permission_turn_id IS NULL,0),
           CASE WHEN s.state='working' AND p.turn_id=p.latest_user_turn_id THEN p.latest_user_item_id END
         FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
         JOIN sessions s USING(session_key)
         WHERE p.session_key=?1 AND reviewq_presence_live(p.seen_at_ms)",
            [key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let (active_turn, request, ready, idle, active_prompt) =
        if let Some((generation, seen, request, working, idle, prompt)) = live {
            (
                seen.filter(|_| working).as_deref().map(parse).transpose()?,
                request.as_deref().map(parse).transpose()?,
                fresh(db, &lead, &generation)?.1,
                idle,
                prompt.as_deref().map(parse).transpose()?,
            )
        } else {
            (None, None, None, false, None)
        };
    let terminal = if let Some(turn) = turn {
        db.query_row(
            "SELECT generation,normal FROM session_turns WHERE session_key=?1 AND turn_id=?2",
            params![key, turn.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .map(|(generation, normal)| TurnResult {
            turn,
            generation,
            normal,
        })
    } else {
        None
    };
    Ok(ClaudeWorkflowContext {
        session,
        active_turn,
        active_prompt,
        idle,
        request,
        ready,
        terminal,
    })
}
