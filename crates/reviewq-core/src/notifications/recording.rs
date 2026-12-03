//! Recording a notification, announcing what a write added or dismissed, and the inbox
//! revision every stored page position is checked against.

use reviewq_protocol::api::notifications::NotificationAction;
use reviewq_protocol::events::{MAX_INVALIDATION_KEYS, ResourceKey};
use reviewq_protocol::ids::NotificationId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, params};

use super::inbox::{assign, selection};
use super::{DESKTOP, Observation};
use crate::Error;
use crate::queue;
use crate::rows::{parse, stored};

/// Records one notification once: a repeat of its source and occurrence records nothing and
/// answers `None`.
pub(crate) fn record_notification(
    db: &Connection,
    input: Observation,
) -> Result<Option<NotificationId>, Error> {
    let id = uuid::Uuid::new_v4().to_string();
    let changed = db.execute(
        "INSERT INTO notifications(notification_id, source, occurrence_id, kind, review_id, run_id,
                                    session_key, event_ref, label, occurred_at_ms, desktop_episode,
                                    provider)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(source, occurrence_id) DO NOTHING",
        params![
            id,
            input.source.as_str(),
            input.occurrence_id,
            input.kind.as_str(),
            input.review.as_str(),
            input.run.as_ref().map(|v| v.as_str()),
            input.session.as_ref().map(|v| v.as_str()),
            input.event_ref,
            input.label,
            input.occurred_at_ms,
            input.desktop_episode,
            input.provider.as_ref().map(|v| v.as_str()),
        ],
    )?;
    (changed == 1).then(|| parse(&id)).transpose()
}

/// Announces the notifications a transaction added or dismissed, and wakes the desktop job.
pub(crate) fn publish(tx: &mut WriteTransaction<'_>, ids: &[NotificationId]) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    tx.touch(DESKTOP);
    queue::advance(tx)?;
    let mut keys = vec![ResourceKey::Queue];
    if ids.len() < MAX_INVALIDATION_KEYS {
        keys.extend(
            ids.iter()
                .cloned()
                .map(|id| ResourceKey::Notification(Some(id))),
        );
    } else {
        keys.push(ResourceKey::Notification(None));
    }
    crate::events::record(tx, &keys)?;
    Ok(())
}

/// Dismisses notifications whose cause is over, as the reviewer's own dismissal does, and
/// returns those it changed for the caller to publish.
pub(crate) fn withdraw(
    db: &Connection,
    ids: Vec<NotificationId>,
) -> Result<Vec<NotificationId>, Error> {
    if ids.is_empty() {
        return Ok(ids);
    }
    let selection = selection(&ids)?;
    Ok(assign(db, NotificationAction::Dismiss, ids, &selection)?.0)
}

/// The inbox revision.
pub(super) fn inbox_revision(db: &Connection) -> Result<Revision, Error> {
    stored(db.query_row(
        "SELECT revision FROM inbox_revision WHERE singleton=1",
        [],
        |row| row.get::<_, i64>(0),
    )?)
}

/// Moves the inbox revision on, after a change to what a stored page position read.
pub(super) fn advance_inbox(db: &Connection) -> Result<(), Error> {
    db.prepare_cached("UPDATE inbox_revision SET revision=revision+1 WHERE singleton=1")?
        .execute([])?;
    Ok(())
}
