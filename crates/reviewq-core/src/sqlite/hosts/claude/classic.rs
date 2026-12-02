use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, RunId, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::workflow::ensure_lead;
use crate::access::AppError;
use crate::hosts::ClaudeClassicEvent;
use crate::hosts::identity::LeadTarget;
use crate::sqlite::workspace::advance_queue;

pub(super) fn record(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    event: ClaudeClassicEvent,
) -> Result<(), AppError> {
    let db = &**tx;
    ensure_lead(db, &lead)?;
    let key = lead.session_key().as_str();
    if let ClaudeClassicEvent::Disconnected { generation } = event {
        store_ended(tx, lead.run_id(), lead.session_key(), &generation, false)?;
        return Ok(());
    }
    // Claude runs this hook as a command from the running session, and a hook that fails is
    // not sent again, so the event shows the session present and is accepted until the
    // companion counts as gone. While the companion is live, its stored turn is the one
    // running; while it is unknown, that turn may be out of date.
    let companion: Option<(bool, Option<String>)> = db
        .query_row(
            "SELECT reviewq_companion_live(c.seen_at_ms),
               CASE WHEN s.host_activity IN ('working','blocked') THEN c.turn_id END
             FROM claude_companions c JOIN sessions s USING(session_key)
             WHERE c.session_key=?1 AND NOT reviewq_companion_gone(c.seen_at_ms)",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((live, active)) = companion else {
        return Err(AppError::Unavailable);
    };
    if !live && matches!(event, ClaudeClassicEvent::PermissionPending) {
        // Stored unbound and shown as blocked now; the companion's next report binds it to the
        // turn and step it names and raises the alert for that turn.
        let changed = db.execute(
            "UPDATE claude_companions SET permission_unbound=1 WHERE session_key=?1 AND permission_unbound=0",
            [key],
        )?;
        if changed != 0 {
            crate::sqlite::hosts::record_activity(db, key, Some("blocked"), true)?;
            affected(tx, &lead)?;
        }
        return Ok(());
    }
    if matches!(event, ClaudeClassicEvent::Display) {
        // A message Claude began or finished displaying shows in the session's history.
        crate::events::record(
            tx,
            &[ResourceKey::History(Some(lead.session_key().clone()))],
        )?;
        return Ok(());
    }
    let Some(active) = active else {
        return Err(AppError::Unavailable);
    };
    match event {
        ClaudeClassicEvent::PermissionPending => {
            let changed = db.execute(
                "UPDATE claude_companions SET permission_turn_id=?2,permission_step=turn_step,
                   permission_unbound=0
                 WHERE session_key=?1 AND permission_turn_id IS NOT ?2
                   AND NOT EXISTS(SELECT 1 FROM claude_turns WHERE session_key=?1 AND turn_id=?2)",
                params![key, active],
            )?;
            if changed != 0 {
                crate::sqlite::hosts::record_activity(db, key, Some("blocked"), true)?;
                if let Some(event) = permission_alert(db, &lead, active)? {
                    crate::sqlite::notifications::publish(tx, &[event])?;
                }
                affected(tx, &lead)?;
            }
        }
        _ => return Err(AppError::Conflict),
    }
    Ok(())
}

/// Raises the alert that `lead`'s session waits on permission in `turn`, once per turn.
pub(super) fn permission_alert(
    db: &Connection,
    lead: &LeadTarget,
    turn: String,
) -> Result<Option<NotificationId>, AppError> {
    let occurrence = crate::notifications::NativeOccurrence {
        kind: NotificationKind::AgentPermission,
        native_ref: turn,
        at_ms: Some(unix_millis().ok_or(AppError::Internal)?),
        desktop_episode: None,
    };
    crate::sqlite::notifications::native::insert(
        db,
        crate::hosts::identity::HostProvider::Claude,
        lead.target(),
        occurrence,
    )
}

/// Stores `generation` of the companion of `session` as ended, which counts as gone at once,
/// and announces the change. A companion that said it disconnected is ended as it is; with
/// `if_silent`, as the tick ends companions that went silent, only while it still counts as
/// gone, because a report may have landed since the tick read it. The next report of the same
/// generation makes it live again, and a different generation may take it over at once.
pub(super) fn store_ended(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    if_silent: bool,
) -> Result<(), AppError> {
    let changed = tx.execute(
        "UPDATE claude_companions SET seen_at_ms=0 WHERE session_key=?1 AND generation=?2
           AND seen_at_ms<>0 AND (?3=0 OR reviewq_companion_gone(seen_at_ms))",
        params![session.as_str(), generation, if_silent],
    )?;
    if changed != 0 {
        announce(tx, run, session)?;
    }
    Ok(())
}

fn affected(tx: &mut WriteTransaction<'_>, lead: &LeadTarget) -> Result<(), AppError> {
    announce(tx, lead.run_id(), lead.session_key())
}

fn announce(
    tx: &mut WriteTransaction<'_>,
    run: &RunId,
    session: &SessionKey,
) -> Result<(), AppError> {
    advance_queue(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Run(Some(run.clone())),
            ResourceKey::Session(Some(session.clone())),
        ],
    )?;
    Ok(())
}
