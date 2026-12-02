//! Inbox occurrence admission, scoped projection and exact-ID acknowledgement.

use std::collections::HashSet;
mod desktop;
pub(crate) mod gitlab;
pub(crate) mod native;

use crate::access::{Actor, AppError, AppFuture};
use crate::events::Snapshot;
use crate::notifications::{
    InboxChange, InboxItem, InboxPage, InboxPosition, InboxStore, InboxView, MAX_INBOX_PAGE,
    MAX_INBOX_SELECTION, Notification, NotificationAction, ReviewContext, UnreadCounts,
};
use reviewq_protocol::events::{MAX_INVALIDATION_KEYS, ResourceKey};
use reviewq_protocol::ids::NotificationId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, Row, params};

use crate::Core;
use crate::events::snapshot;
use crate::sqlite::queue::{parse, text};
use crate::sqlite::workspace::{ReadScope, actor_key, scope, settings_revision};

impl InboxStore for Core {
    fn read_inbox_item(
        &self,
        actor: Actor,
        id: NotificationId,
    ) -> AppFuture<'_, Snapshot<InboxItem>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| snapshot(tx, inbox_item(tx, actor, id)?))
                .await
        })
    }

    fn read_inbox(
        &self,
        actor: Actor,
        view: InboxView,
        after: Option<InboxPosition>,
        limit: u16,
    ) -> AppFuture<'_, Snapshot<InboxPage>> {
        Box::pin(async move {
            if !(1..=MAX_INBOX_PAGE).contains(&limit) {
                return Err(AppError::InvalidRequest);
            }
            self.store()
                .read(move |tx| snapshot(tx, page(tx, actor, view, after, limit)?))
                .await
        })
    }

    fn assign_notifications(
        &self,
        actor: Actor,
        action: NotificationAction,
        ids: Vec<NotificationId>,
    ) -> AppFuture<'_, Snapshot<InboxChange>> {
        Box::pin(async move {
            if ids.is_empty() || ids.len() > MAX_INBOX_SELECTION {
                return Err(AppError::InvalidRequest);
            }
            let mut deduplicated = HashSet::new();
            let ids: Vec<_> = ids
                .into_iter()
                .filter(|id| deduplicated.insert(id.clone()))
                .collect();
            let selection = selection(&ids)?;
            self.store()
                .write(move |tx| {
                    let (scope_code, scope_id) = define_scope(scope(tx, &actor)?);
                    let authorized_sql = format!(
                        "SELECT count(*) FROM json_each(?3) selected
                     JOIN notifications n ON n.notification_id=selected.value
                     JOIN reviews r ON r.review_id=n.review_id WHERE {SCOPE_PREDICATE}"
                    );
                    let approved: i64 = tx
                        .prepare_cached(&authorized_sql)?
                        .query_row(params![scope_code, scope_id, selection], |row| row.get(0))?;
                    if approved != ids.len() as i64 {
                        return Err(AppError::NotFound);
                    }
                    let (affected, stage_changed) = assign(tx, action, ids, &selection)?;
                    if !affected.is_empty() {
                        let mut keys = if affected.len() <= 31 {
                            affected
                                .iter()
                                .map(|id| ResourceKey::Notification(Some(id.clone())))
                                .collect::<Vec<_>>()
                        } else {
                            vec![ResourceKey::Notification(None)]
                        };
                        if stage_changed {
                            crate::sqlite::workspace::advance_queue(tx)?;
                        }
                        keys.push(ResourceKey::Queue);
                        crate::events::record(tx, &keys)?;
                    }
                    let counts = counts(tx, scope_code, &scope_id, i64::MAX)?;
                    snapshot(tx, InboxChange { affected, counts })
                })
                .await
        })
    }
}

const SCOPE_PREDICATE: &str = "(?1=0 OR (?1=1 AND EXISTS(
        SELECT 1 FROM configured_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id
      )) OR (?1=2 AND n.review_id=?2))";

const JOIN_SCOPE: &str = "FROM notifications n JOIN reviews r ON r.review_id=n.review_id
    WHERE n.ordinal<=?3 AND n.dismissed_at_ms IS NULL";

const NOTIFICATION_COLUMNS: &str = "n.notification_id, n.source, n.kind, n.review_id, n.run_id,
    n.session_key, n.label, n.occurred_at_ms, n.read_at_ms, n.notified_at_ms, n.event_ref,
    (SELECT d.state FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
     WHERE m.notification_id=n.notification_id),
    (SELECT d.reason FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
     WHERE m.notification_id=n.notification_id)";

fn inbox_item(db: &Connection, actor: Actor, id: NotificationId) -> Result<InboxItem, AppError> {
    let (scope_code, scope_id) = define_scope(scope(db, &actor)?);
    let sql = format!(
        "SELECT {NOTIFICATION_COLUMNS}, n.dismissed_at_ms IS NOT NULL
         FROM notifications n JOIN reviews r USING(review_id)
         WHERE n.notification_id=?3 AND {SCOPE_PREDICATE}"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![scope_code, scope_id, id.as_str()])?;
    let row = rows.next()?.ok_or(AppError::NotFound)?;
    let (item, dismissed) = (decode(row)?, row.get(13)?);
    drop(rows);
    let review_context = review_contexts(db, std::slice::from_ref(&item), i64::MAX)?
        .pop()
        .ok_or(AppError::Internal)?;
    Ok(InboxItem {
        item,
        review_context,
        dismissed,
    })
}

/// The JSON array of `ids` that the inbox statements select from.
fn selection(ids: &[NotificationId]) -> Result<String, AppError> {
    serde_json::to_string(&ids.iter().map(|id| id.as_str()).collect::<Vec<_>>())
        .map_err(|_| AppError::Internal)
}

/// Dismisses notifications whose cause is over, as the reviewer's own dismissal does, and
/// returns those it changed for the caller to announce.
pub(crate) fn withdraw(
    db: &Connection,
    ids: Vec<NotificationId>,
) -> Result<Vec<NotificationId>, AppError> {
    if ids.is_empty() {
        return Ok(ids);
    }
    let selection = selection(&ids)?;
    Ok(assign(db, NotificationAction::Dismiss, ids, &selection)?.0)
}

/// Applies `action` to the selected notifications that it changes. A change moves the inbox
/// revision, which every stored page position is checked against.
fn assign(
    db: &Connection,
    action: NotificationAction,
    ids: Vec<NotificationId>,
    selection: &str,
) -> Result<(Vec<NotificationId>, bool), AppError> {
    let (field, only_if) = match action {
        NotificationAction::Read => ("read_at_ms=?2", "AND read_at_ms IS NULL"),
        NotificationAction::Unread => ("read_at_ms=NULL", "AND read_at_ms IS NOT NULL"),
        NotificationAction::Dismiss => ("dismissed_at_ms=?2", ""),
    };
    let sql = format!(
        "UPDATE notifications SET {field} WHERE dismissed_at_ms IS NULL {only_if}
         AND notification_id IN (SELECT value FROM json_each(?1))
         RETURNING notification_id, source='gitlab' AND kind IN ('reply','edited_reply')"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = match action {
        NotificationAction::Unread => statement.query([selection])?,
        _ => statement.query(params![selection, unix_millis().ok_or(AppError::Internal)?])?,
    };
    let mut updates = HashSet::<NotificationId>::new();
    let mut stage_changed = false;
    while let Some(row) = rows.next()? {
        updates.insert(parse(text(row, 0)?)?);
        stage_changed |= row.get::<_, bool>(1)?;
    }
    drop(rows);
    if !updates.is_empty() {
        db.prepare_cached(
            "UPDATE service_state SET inbox_revision=inbox_revision+1 WHERE singleton=1",
        )?
        .execute([])?;
    }
    Ok((
        ids.into_iter().filter(|id| updates.contains(id)).collect(),
        stage_changed,
    ))
}

fn define_scope(scope: ReadScope) -> (i64, String) {
    match scope {
        ReadScope::Local => (0, String::new()),
        ReadScope::Agent => (1, String::new()),
        ReadScope::Review(id) => (2, id.to_string()),
    }
}

fn page(
    db: &Connection,
    actor: Actor,
    view: InboxView,
    after: Option<InboxPosition>,
    limit: u16,
) -> Result<InboxPage, AppError> {
    use sha2::{Digest, Sha256};

    let (scope_code, scope_id) = define_scope(scope(db, &actor)?);
    let mut digest = Sha256::new();
    digest.update(actor_key(&actor));
    digest.update(settings_revision(db)?.get().to_be_bytes());
    let scope_key: [u8; 32] = digest.finalize().into();
    let revision = Revision::try_from(db.query_row(
        "SELECT inbox_revision FROM service_state WHERE singleton=1",
        [],
        |row| row.get::<_, i64>(0),
    )?)
    .map_err(|_| AppError::Internal)?;
    let (watermark, time, source, id) = if let Some(position) = &after {
        if position.scope != scope_key
            || position.revision != revision
            || position.limit != limit
            || position.view != view
        {
            return Err(AppError::CursorExpired);
        }
        (
            position.watermark,
            Some(position.occurred_at_ms),
            position.source.to_string(),
            position.id.as_str(),
        )
    } else {
        let watermark = db.query_row(
            "SELECT coalesce(max(ordinal), 0) FROM notifications",
            [],
            |row| row.get(0),
        )?;
        (watermark, None, String::new(), "")
    };
    let sql = format!(
        "SELECT {NOTIFICATION_COLUMNS}
         {JOIN_SCOPE} AND {SCOPE_PREDICATE}
           AND (?4 OR n.read_at_ms IS NULL)
           AND (?5 IS NULL OR n.occurred_at_ms<?5 OR
             (n.occurred_at_ms=?5 AND (n.source>?6 OR (n.source=?6 AND n.notification_id<?7))))
         ORDER BY n.occurred_at_ms DESC, n.source ASC, n.notification_id DESC LIMIT ?8"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![
        scope_code,
        scope_id,
        watermark,
        view == InboxView::All,
        time,
        source,
        id,
        limit + 1,
    ])?;
    let mut items = Vec::with_capacity(usize::from(limit));
    let mut next = None;
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            next = items.last().map(|item: &Notification| InboxPosition {
                scope: scope_key,
                limit,
                view,
                watermark,
                revision,
                occurred_at_ms: item.occurred_at_ms,
                source: item.source,
                id: item.id.clone(),
            });
            break;
        }
        items.push(decode(row)?);
    }
    drop(rows);
    let review_contexts = review_contexts(db, &items, watermark)?;
    Ok(InboxPage {
        items,
        review_contexts,
        next,
        counts: counts(db, scope_code, &scope_id, watermark)?,
    })
}

fn review_contexts(
    db: &Connection,
    items: &[Notification],
    watermark: i64,
) -> Result<Vec<ReviewContext>, AppError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::with_capacity(items.len());
    let reviews = items
        .iter()
        .map(|item| item.review.as_str())
        .filter(|id| seen.insert(*id))
        .collect::<Vec<_>>();
    let selected = serde_json::to_string(&reviews).map_err(|_| AppError::Internal)?;
    let mut statement = db.prepare_cached(
        "SELECT r.review_id,r.title,r.project_path,r.iid,
                (SELECT json_group_array(json_array(ticket_key,title)) FROM (
                    SELECT ticket_key, coalesce(min(CASE WHEN retained THEN title END), min(title)) AS title
                    FROM (
                        SELECT i.ticket_key, i.title, 0 AS retained FROM scoped_review_issues si
                        JOIN scoped_issues i USING(board_id,ticket_key) WHERE si.review_id=r.review_id
                        UNION ALL SELECT ticket_key, title, 1 FROM retained_review_tickets WHERE review_id=r.review_id
                    ) GROUP BY ticket_key ORDER BY ticket_key LIMIT 16)),
                e.our_comments,
                (SELECT count(*) FROM notifications n WHERE n.review_id=r.review_id
                    AND n.ordinal<=?2 AND n.source='gitlab' AND n.kind IN ('reply','edited_reply')
                    AND n.read_at_ms IS NULL AND n.dismissed_at_ms IS NULL),
                e.personal_approval
         FROM json_each(?1) p JOIN reviews r ON r.review_id=p.value
         JOIN review_activity_evidence e ON e.review_id=r.review_id
         ORDER BY p.key",
    )?;
    let mut rows = statement.query(params![selected, watermark])?;
    let mut contexts = Vec::with_capacity(reviews.len());
    while let Some(row) = rows.next()? {
        let tickets = serde_json::from_str::<Vec<(String, String)>>(text(row, 4)?)
            .map_err(|_| AppError::Internal)?;
        let ticket_keys = tickets
            .iter()
            .map(|(key, _)| parse(key))
            .collect::<Result<_, _>>()?;
        contexts.push(ReviewContext {
            review_id: parse(text(row, 0)?)?,
            title: row.get(1)?,
            ticket_title: tickets.into_iter().next().map(|(_, title)| title),
            project_path: row.get(2)?,
            iid: row
                .get::<_, i64>(3)?
                .try_into()
                .map_err(|_| AppError::Internal)?,
            ticket_keys,
            our_comments: row
                .get::<_, i64>(5)?
                .try_into()
                .map_err(|_| AppError::Internal)?,
            unread_replies: row
                .get::<_, i64>(6)?
                .try_into()
                .map_err(|_| AppError::Internal)?,
            personal_approval: row.get(7)?,
        });
    }
    Ok(contexts)
}

fn decode(row: &Row<'_>) -> Result<Notification, AppError> {
    Ok(Notification {
        id: parse(text(row, 0)?)?,
        source: parse(text(row, 1)?)?,
        kind: parse(text(row, 2)?)?,
        review: parse(text(row, 3)?)?,
        run: row
            .get::<_, Option<String>>(4)?
            .as_deref()
            .map(parse)
            .transpose()?,
        session: row
            .get::<_, Option<String>>(5)?
            .as_deref()
            .map(parse)
            .transpose()?,
        label: row.get(6)?,
        occurred_at_ms: row.get(7)?,
        read_at_ms: row.get(8)?,
        notified_at_ms: row.get(9)?,
        event_ref: row.get(10)?,
        desktop_status: row.get(11)?,
        desktop_reason: row.get(12)?,
    })
}

fn counts(
    db: &Connection,
    scope: i64,
    scope_id: &str,
    watermark: i64,
) -> Result<UnreadCounts, AppError> {
    let sql = format!(
        "SELECT count(*), count(DISTINCT n.review_id) {JOIN_SCOPE} AND {SCOPE_PREDICATE} AND n.read_at_ms IS NULL"
    );
    let (events, mrs): (i64, i64) =
        db.query_row(&sql, params![scope, scope_id, watermark], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(UnreadCounts {
        event_count: u64::try_from(events).map_err(|_| AppError::Internal)?,
        mr_count: u64::try_from(mrs).map_err(|_| AppError::Internal)?,
    })
}

/// Announces the notifications a transaction added or dismissed.
pub(crate) fn publish(
    tx: &mut reviewq_store::WriteTransaction<'_>,
    ids: &[NotificationId],
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    tx.touch(crate::notifications::DESKTOP);
    crate::sqlite::workspace::advance_queue(tx)?;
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

pub(crate) fn insert_notification(
    db: &Connection,
    input: crate::notifications::Observation,
) -> Result<Option<NotificationId>, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let changed = db.execute(
        "INSERT INTO notifications(notification_id, source, occurrence_id, kind, review_id, run_id,
                                    session_key, event_ref, label, occurred_at_ms, desktop_eligible, desktop_episode)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)
         ON CONFLICT(source, occurrence_id) DO NOTHING",
        params![
            id,
            input.source.to_string(),
            input.occurrence_id,
            input.kind.to_string(),
            input.review.as_str(),
            input.run.as_ref().map(|v| v.as_str()),
            input.session.as_ref().map(|v| v.as_str()),
            input.event_ref,
            input.label,
            input.occurred_at_ms, input.desktop_episode,
        ],
    )?;
    (changed == 1).then(|| parse(&id)).transpose()
}
