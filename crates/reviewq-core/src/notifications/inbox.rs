//! The inbox: a page of notifications in the actor's reach, one item, the review context each
//! page carries, the unread counts, and marking items read, unread or dismissed.

use std::collections::HashSet;

use reviewq_protocol::api::notifications::{
    self as dto, InboxView, NotificationAction, NotificationKind, NotificationSource, Tab,
};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{NotificationId, PageCursor, ResourceId, ReviewId, TicketKey};
use reviewq_protocol::reply::Page;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::recording::{advance_inbox, inbox_revision};
use super::{DESKTOP, Notification};
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::queue;
use crate::rows::{parse, parsed_optional, text};
use crate::settings;
use crate::{Core, Error};

/// The most notifications one page holds, and the page size when the query names none.
const MAX_INBOX_PAGE: u16 = 100;
/// The most notifications one change may select.
const MAX_INBOX_SELECTION: usize = 2000;
/// What seals the inbox's page cursor, so no other page's cursor opens as one.
const CURSOR_SCOPE: &[u8] = b"browser-inbox";
/// Whether the notification's review is in the actor's reach: the local operator sees every
/// review, an agent the configured projects', a review's own session that review's.
const SCOPE_PREDICATE: &str = "(?1=0 OR (?1=1 AND EXISTS(
        SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id
      )) OR (?1=2 AND n.review_id=?2))";
/// The notifications up to the page's watermark that are not dismissed, with their reviews.
const JOIN_SCOPE: &str = "FROM notifications n JOIN reviews r ON r.review_id=n.review_id
    WHERE n.ordinal<=?3 AND n.dismissed=0";
const NOTIFICATION_COLUMNS: &str = "n.notification_id, n.source, n.kind, n.review_id, n.run_id,
    n.session_key, n.label, n.occurred_at_ms, n.read_at_ms, n.notified_at_ms, n.event_ref,
    (SELECT d.state FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
     WHERE m.notification_id=n.notification_id),
    (SELECT d.reason FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
     WHERE m.notification_id=n.notification_id), n.provider";

/// The inbox's page cursor as it is sealed.
#[derive(Deserialize, Serialize)]
struct InboxCursor {
    scope: [u8; 32],
    limit: u16,
    view: InboxView,
    watermark: i64,
    revision: u64,
    occurred_at_ms: i64,
    sort_key: String,
    id: String,
}

impl InboxCursor {
    fn position(self) -> Result<InboxPosition, Error> {
        Ok(InboxPosition {
            scope: self.scope,
            limit: self.limit,
            view: self.view,
            watermark: self.watermark,
            revision: Revision::try_from(self.revision).map_err(|_| Error::CursorExpired)?,
            occurred_at_ms: self.occurred_at_ms,
            sort_key: self.sort_key,
            id: self.id.parse().map_err(|_| Error::InvalidRequest)?,
        })
    }
}

/// Where the next page starts: the page's scope, size, view, watermark and inbox revision, and
/// the last item it showed.
#[derive(Clone, Debug, Eq, PartialEq)]
struct InboxPosition {
    scope: [u8; 32],
    limit: u16,
    view: InboxView,
    watermark: i64,
    revision: Revision,
    occurred_at_ms: i64,
    /// The item's provider, or its source when it has none: the order within one millisecond.
    sort_key: String,
    id: NotificationId,
}

struct InboxPage {
    items: Vec<Notification>,
    review_contexts: Vec<ReviewContext>,
    next: Option<InboxPosition>,
    counts: UnreadCounts,
}

/// An exact occurrence from a notification link, even if it has since been dismissed.
struct InboxItem {
    item: Notification,
    review_context: ReviewContext,
    dismissed: bool,
}

/// Compact context shared by all occurrences for a review on the same page.
struct ReviewContext {
    review_id: ReviewId,
    title: String,
    ticket_title: Option<String>,
    project_path: String,
    iid: MergeRequestIid,
    ticket_keys: Vec<TicketKey>,
    our_comments: u64,
    unread_replies: u64,
    personal_approval: Option<bool>,
}

struct UnreadCounts {
    event_count: u64,
    mr_count: u64,
}

/// One page of the inbox, as the API sends it. The cursor is opened before the size is
/// checked.
pub(super) async fn read_page(
    core: &Core,
    actor: Actor,
    view: InboxView,
    limit: Option<u16>,
    cursor: Option<String>,
) -> Result<Snapshot<dto::NotificationPage>, Error> {
    let limit = limit.unwrap_or(MAX_INBOX_PAGE);
    let after = cursor
        .as_deref()
        .map(|token| {
            core.decode_cursor::<InboxCursor>(CURSOR_SCOPE, token)?
                .position()
        })
        .transpose()?;
    if !(1..=MAX_INBOX_PAGE).contains(&limit) {
        return Err(Error::InvalidRequest);
    }
    let stored = core
        .store()
        .read(move |db| snapshot(db, page(db, actor, view, after, limit)?))
        .await?;
    let InboxPage {
        items,
        review_contexts,
        next,
        counts,
    } = stored.value;
    let next = next
        .map(|position| -> Result<_, Error> {
            let token = core.encode_cursor(
                CURSOR_SCOPE,
                &InboxCursor {
                    scope: position.scope,
                    limit: position.limit,
                    view,
                    watermark: position.watermark,
                    revision: position.revision.get(),
                    occurred_at_ms: position.occurred_at_ms,
                    sort_key: position.sort_key,
                    id: position.id.to_string(),
                },
            )?;
            PageCursor::new(&token).map_err(|_| Error::Internal)
        })
        .transpose()?;
    let items = items
        .into_iter()
        .map(project_notification)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Snapshot {
        value: dto::NotificationPage {
            page: Page::new(items, next).ok_or(Error::Internal)?,
            counts: project_counts(counts)?,
            review_contexts: review_contexts
                .into_iter()
                .map(project_review_context)
                .collect::<Result<_, _>>()?,
        },
        cursor: stored.cursor,
    })
}

/// One notification in the actor's reach, as the API sends it.
pub(super) async fn read_item(
    core: &Core,
    actor: Actor,
    id: &str,
) -> Result<Snapshot<dto::NotificationDetail>, Error> {
    let id: NotificationId = id.parse().map_err(|_| Error::InvalidRequest)?;
    let stored = core
        .store()
        .read(move |db| snapshot(db, inbox_item(db, actor, id)?))
        .await?;
    let InboxItem {
        item,
        review_context,
        dismissed,
    } = stored.value;
    Ok(Snapshot {
        value: dto::NotificationDetail {
            item: project_notification(item)?,
            review_context: project_review_context(review_context)?,
            dismissed,
        },
        cursor: stored.cursor,
    })
}

/// Marks the selected notifications, each in the actor's reach, and answers those it changed
/// with the unread counts after.
pub(super) async fn update(
    core: &Core,
    actor: Actor,
    request: dto::StateRequest,
) -> Result<Snapshot<dto::StateResult>, Error> {
    let action = request.action;
    let ids = request
        .ids
        .iter()
        .map(|id| id.as_str().parse().map_err(|_| Error::InvalidRequest))
        .collect::<Result<Vec<NotificationId>, _>>()?;
    if ids.is_empty() || ids.len() > MAX_INBOX_SELECTION {
        return Err(Error::InvalidRequest);
    }
    let mut deduplicated = HashSet::new();
    let ids: Vec<_> = ids
        .into_iter()
        .filter(|id| deduplicated.insert(id.clone()))
        .collect();
    let selection = selection(&ids)?;
    let stored = core
        .store()
        .write(move |tx| {
            let (scope_code, scope_id) = define_scope(crate::sessions::scope(tx, &actor)?);
            let authorized_sql = format!(
                "SELECT count(*) FROM json_each(?3) selected
                 JOIN notifications n ON n.notification_id=selected.value
                 JOIN reviews r ON r.review_id=n.review_id WHERE {SCOPE_PREDICATE}"
            );
            let approved: i64 = tx
                .prepare_cached(&authorized_sql)?
                .query_row(params![scope_code, scope_id, selection], |row| row.get(0))?;
            if approved != ids.len() as i64 {
                return Err(Error::NotFound);
            }
            let (affected, stage_changed) = assign(tx, action, ids, &selection)?;
            if !affected.is_empty() {
                tx.touch(DESKTOP);
                let mut keys = if affected.len() <= 31 {
                    affected
                        .iter()
                        .map(|id| ResourceKey::Notification(Some(id.clone())))
                        .collect::<Vec<_>>()
                } else {
                    vec![ResourceKey::Notification(None)]
                };
                if stage_changed {
                    queue::advance(tx)?;
                }
                keys.push(ResourceKey::Queue);
                crate::events::record(tx, &keys)?;
            }
            let counts = counts(tx, scope_code, &scope_id, i64::MAX)?;
            snapshot(tx, (affected, counts))
        })
        .await?;
    let (affected, counts) = stored.value;
    Ok(Snapshot {
        value: dto::StateResult {
            affected_ids: affected
                .iter()
                .map(|id| ResourceId::new(id.as_str()).map_err(|_| Error::Internal))
                .collect::<Result<_, _>>()?,
            counts: project_counts(counts)?,
        },
        cursor: stored.cursor,
    })
}

/// The JSON array of `ids` that the inbox statements select from.
pub(super) fn selection(ids: &[NotificationId]) -> Result<String, Error> {
    serde_json::to_string(&ids.iter().map(|id| id.as_str()).collect::<Vec<_>>())
        .map_err(|_| Error::Internal)
}

/// Applies `action` to the selected notifications that are not dismissed and that it changes,
/// and says whether a Git hosting reply changed, which moves the review's stage. A change moves
/// the inbox revision.
pub(super) fn assign(
    db: &Connection,
    action: NotificationAction,
    ids: Vec<NotificationId>,
    selection: &str,
) -> Result<(Vec<NotificationId>, bool), Error> {
    let (field, only_if) = match action {
        NotificationAction::Read => ("read_at_ms=?2", "AND read_at_ms IS NULL"),
        NotificationAction::Unread => ("read_at_ms=NULL", "AND read_at_ms IS NOT NULL"),
        NotificationAction::Dismiss => ("dismissed=1", ""),
    };
    let sql = format!(
        "UPDATE notifications SET {field} WHERE dismissed=0 {only_if}
         AND notification_id IN (SELECT value FROM json_each(?1))
         RETURNING notification_id, source='{git_hosting}' AND kind IN ('{reply}','{edited}')",
        git_hosting = NotificationSource::GitHosting.as_str(),
        reply = NotificationKind::Reply.as_str(),
        edited = NotificationKind::EditedReply.as_str(),
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = match action {
        NotificationAction::Read => {
            statement.query(params![selection, unix_millis().ok_or(Error::Internal)?])?
        }
        NotificationAction::Unread | NotificationAction::Dismiss => statement.query([selection])?,
    };
    let mut updates = HashSet::<NotificationId>::new();
    let mut stage_changed = false;
    while let Some(row) = rows.next()? {
        updates.insert(parse(text(row, 0)?)?);
        stage_changed |= row.get::<_, bool>(1)?;
    }
    drop(rows);
    if !updates.is_empty() {
        advance_inbox(db)?;
    }
    Ok((
        ids.into_iter().filter(|id| updates.contains(id)).collect(),
        stage_changed,
    ))
}

fn inbox_item(db: &Connection, actor: Actor, id: NotificationId) -> Result<InboxItem, Error> {
    let (scope_code, scope_id) = define_scope(crate::sessions::scope(db, &actor)?);
    let sql = format!(
        "SELECT {NOTIFICATION_COLUMNS}, n.dismissed
         FROM notifications n JOIN reviews r USING(review_id)
         WHERE n.notification_id=?3 AND {SCOPE_PREDICATE}"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![scope_code, scope_id, id.as_str()])?;
    let row = rows.next()?.ok_or(Error::NotFound)?;
    let (item, dismissed) = (decode(row)?, row.get(14)?);
    drop(rows);
    let review_context = review_contexts(db, std::slice::from_ref(&item), i64::MAX)?
        .pop()
        .ok_or(Error::Internal)?;
    Ok(InboxItem {
        item,
        review_context,
        dismissed,
    })
}

fn define_scope(scope: crate::sessions::ReadScope) -> (i64, String) {
    match scope {
        crate::sessions::ReadScope::Local => (0, String::new()),
        crate::sessions::ReadScope::Agent => (1, String::new()),
        crate::sessions::ReadScope::Review(id) => (2, id.to_string()),
    }
}

fn page(
    db: &Connection,
    actor: Actor,
    view: InboxView,
    after: Option<InboxPosition>,
    limit: u16,
) -> Result<InboxPage, Error> {
    let (scope_code, scope_id) = define_scope(crate::sessions::scope(db, &actor)?);
    let mut digest = Sha256::new();
    digest.update(actor.key());
    digest.update(settings::revision(db)?.get().to_be_bytes());
    let scope_key: [u8; 32] = digest.finalize().into();
    let revision = inbox_revision(db)?;
    let (watermark, time, sort_key, id) = if let Some(position) = &after {
        if position.scope != scope_key
            || position.revision != revision
            || position.limit != limit
            || position.view != view
        {
            return Err(Error::CursorExpired);
        }
        (
            position.watermark,
            Some(position.occurred_at_ms),
            position.sort_key.as_str(),
            position.id.as_str(),
        )
    } else {
        let watermark = db.query_row(
            "SELECT coalesce(max(ordinal), 0) FROM notifications",
            [],
            |row| row.get(0),
        )?;
        (watermark, None, "", "")
    };
    let sql = format!(
        "SELECT {NOTIFICATION_COLUMNS}
         {JOIN_SCOPE} AND {SCOPE_PREDICATE}
           AND (?4 OR n.read_at_ms IS NULL)
           AND (?5 IS NULL OR n.occurred_at_ms<?5 OR
             (n.occurred_at_ms=?5 AND (coalesce(n.provider,n.source)>?6
               OR (coalesce(n.provider,n.source)=?6 AND n.notification_id<?7))))
         ORDER BY n.occurred_at_ms DESC, coalesce(n.provider,n.source) ASC, n.notification_id DESC
         LIMIT ?8"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![
        scope_code,
        scope_id,
        watermark,
        view == InboxView::All,
        time,
        sort_key,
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
                sort_key: item
                    .provider
                    .as_ref()
                    .map_or(item.source.as_str(), |provider| provider.as_str())
                    .to_owned(),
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
) -> Result<Vec<ReviewContext>, Error> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::with_capacity(items.len());
    let reviews = items
        .iter()
        .map(|item| item.review.as_str())
        .filter(|id| seen.insert(*id))
        .collect::<Vec<_>>();
    let selected = serde_json::to_string(&reviews).map_err(|_| Error::Internal)?;
    let sql = format!(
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
                    AND n.ordinal<=?2 AND n.source='{git_hosting}' AND n.kind IN ('{reply}','{edited}')
                    AND n.read_at_ms IS NULL AND n.dismissed=0),
                e.personal_approval
         FROM json_each(?1) p JOIN reviews r ON r.review_id=p.value
         JOIN review_activity_evidence e ON e.review_id=r.review_id
         ORDER BY p.key",
        git_hosting = NotificationSource::GitHosting.as_str(),
        reply = NotificationKind::Reply.as_str(),
        edited = NotificationKind::EditedReply.as_str(),
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![selected, watermark])?;
    let mut contexts = Vec::with_capacity(reviews.len());
    while let Some(row) = rows.next()? {
        let tickets = serde_json::from_str::<Vec<(String, String)>>(text(row, 4)?)
            .map_err(|_| Error::Internal)?;
        let ticket_keys = tickets
            .iter()
            .map(|(key, _)| parse(key))
            .collect::<Result<_, _>>()?;
        contexts.push(ReviewContext {
            review_id: parse(text(row, 0)?)?,
            title: row.get(1)?,
            ticket_title: tickets.into_iter().next().map(|(_, title)| title),
            project_path: row.get(2)?,
            iid: parse(text(row, 3)?)?,
            ticket_keys,
            our_comments: row
                .get::<_, i64>(5)?
                .try_into()
                .map_err(|_| Error::Internal)?,
            unread_replies: row
                .get::<_, i64>(6)?
                .try_into()
                .map_err(|_| Error::Internal)?,
            personal_approval: row.get(7)?,
        });
    }
    Ok(contexts)
}

fn decode(row: &Row<'_>) -> Result<Notification, Error> {
    Ok(Notification {
        id: parse(text(row, 0)?)?,
        source: parse(text(row, 1)?)?,
        kind: parse(text(row, 2)?)?,
        review: parse(text(row, 3)?)?,
        run: parsed_optional(row, 4)?,
        session: parsed_optional(row, 5)?,
        label: row.get(6)?,
        occurred_at_ms: row.get(7)?,
        read_at_ms: row.get(8)?,
        notified_at_ms: row.get(9)?,
        event_ref: row.get(10)?,
        desktop_status: parsed_optional(row, 11)?,
        desktop_reason: parsed_optional(row, 12)?,
        provider: parsed_optional(row, 13)?,
    })
}

fn counts(
    db: &Connection,
    scope: i64,
    scope_id: &str,
    watermark: i64,
) -> Result<UnreadCounts, Error> {
    let sql = format!(
        "SELECT count(*), count(DISTINCT n.review_id) {JOIN_SCOPE} AND {SCOPE_PREDICATE} AND n.read_at_ms IS NULL"
    );
    let (events, mrs): (i64, i64) =
        db.query_row(&sql, params![scope, scope_id, watermark], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(UnreadCounts {
        event_count: u64::try_from(events).map_err(|_| Error::Internal)?,
        mr_count: u64::try_from(mrs).map_err(|_| Error::Internal)?,
    })
}

fn project_notification(value: Notification) -> Result<dto::Notification, Error> {
    let time = |time| Timestamp::from_unix_milliseconds(time).ok_or(Error::Internal);
    Ok(dto::Notification {
        id: ResourceId::new(value.id.as_str()).map_err(|_| Error::Internal)?,
        source: value.source,
        provider: value.provider,
        kind: value.kind,
        review_id: value.review,
        run_id: value.run,
        session_key: value.session,
        label: value.label,
        event_ref: value
            .event_ref
            .map(|id| ResourceId::new(&id).map_err(|_| Error::Internal))
            .transpose()?,
        occurred_at: time(value.occurred_at_ms)?,
        read_at: value.read_at_ms.map(time).transpose()?,
        notified_at: value.notified_at_ms.map(time).transpose()?,
        desktop_status: value.desktop_status.map(|state| state.as_str().to_owned()),
        desktop_reason: value
            .desktop_reason
            .map(|reason| reason.as_str().to_owned()),
        tab: tab(value.kind),
    })
}

/// The review screen's tab a notification of `kind` opens.
fn tab(kind: NotificationKind) -> Tab {
    match kind {
        NotificationKind::Reply
        | NotificationKind::EditedReply
        | NotificationKind::Resolved
        | NotificationKind::Reopened
        | NotificationKind::NewHead => Tab::Changes,
        NotificationKind::AgentQuestion
        | NotificationKind::AgentPermission
        | NotificationKind::AgentFailure
        | NotificationKind::Quota => Tab::Agent,
        NotificationKind::ReportReady
        | NotificationKind::ReportFailed
        | NotificationKind::FollowupReady => Tab::Findings,
        NotificationKind::ApprovalWithdrawn
        | NotificationKind::ActionNeedsInput
        | NotificationKind::FollowupNeedsInput => Tab::Overview,
    }
}

fn project_review_context(value: ReviewContext) -> Result<dto::ReviewContext, Error> {
    Ok(dto::ReviewContext {
        review_id: value.review_id,
        title: value.title,
        ticket_title: value.ticket_title,
        project_path: value.project_path,
        iid: value.iid,
        ticket_keys: value.ticket_keys,
        our_comments: count(value.our_comments)?,
        unread_replies: count(value.unread_replies)?,
        personal_approval: value.personal_approval,
    })
}

fn project_counts(value: UnreadCounts) -> Result<dto::UnreadCounts, Error> {
    Ok(dto::UnreadCounts {
        unread_event_count: count(value.event_count)?,
        unread_mr_count: count(value.mr_count)?,
    })
}

fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use reviewq_protocol::api::notifications::{InboxView, NotificationKind, NotificationSource};
    use reviewq_utils::fs::AbsolutePath;

    use crate::actor::Actor;
    use crate::notifications::{Observation, record_notification};
    use crate::{Core, Error};

    /// Notifications of one millisecond page in the order of their provider, or their source
    /// when they have none, then newest ID first, two to a page with the page cursor. The
    /// provider IDs sort among the sources as the providers' own do.
    #[test]
    fn one_millisecond_pages_by_provider_or_source() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let temp = tempfile::tempdir().unwrap();
                std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let core = Core::open(crate::Options {
                    database: AbsolutePath::from_canonical(temp.path().join("n.sqlite3")).unwrap(),
                    cursor_key: [0; 32],
                    sends_allowed: false,
                    validation: false,
                    stopping: tokio::sync::watch::channel(false).1,
                    agents: &[],
                })
                .await
                .unwrap();
                let sources = [
                    (NotificationSource::Agent, Some("charlie"), "agent-two"),
                    (NotificationSource::Report, None, "report-one"),
                    (NotificationSource::GitHosting, Some("hosting"), "hosting"),
                    (NotificationSource::Action, None, "action"),
                    (NotificationSource::Agent, Some("bravo"), "agent-one"),
                    (NotificationSource::Report, None, "report-two"),
                ];
                let mut expected = core
                    .store()
                    .write(move |tx| {
                        tx.execute(
                            "INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,
                               head_sha,state,updated_at_ms)
                             VALUES('review','https://git.example',1,7,'billing/api','Retries',
                               printf('%040d',0),'open',0)",
                            [],
                        )?;
                        let mut recorded = Vec::new();
                        for (source, provider, occurrence) in sources {
                            let observation = Observation {
                                source,
                                provider: provider.map(|id| id.parse().unwrap()),
                                occurrence_id: occurrence.into(),
                                kind: NotificationKind::ReportReady,
                                review: "review".parse().unwrap(),
                                run: None,
                                session: None,
                                event_ref: None,
                                label: occurrence.into(),
                                occurred_at_ms: 5,
                                desktop_episode: None,
                            };
                            let id = record_notification(tx, observation)?.unwrap();
                            let key = provider.unwrap_or(source.as_str());
                            recorded.push((key.to_owned(), id.to_string()));
                        }
                        Ok::<_, Error>(recorded)
                    })
                    .await
                    .unwrap();
                expected.sort_by(|left, right| left.0.cmp(&right.0).then(right.1.cmp(&left.1)));
                let expected: Vec<String> = expected.into_iter().map(|(_, id)| id).collect();

                let mut seen = Vec::new();
                let mut cursor = None;
                loop {
                    let page = core
                        .notifications()
                        .inbox(Actor::local_operator(), InboxView::All, Some(2), cursor)
                        .await
                        .unwrap();
                    let page = serde_json::to_value(page.value).unwrap();
                    let items = page["items"].as_array().unwrap();
                    assert!(items.len() <= 2);
                    seen.extend(
                        items
                            .iter()
                            .map(|item| item["id"].as_str().unwrap().to_owned()),
                    );
                    match page["nextCursor"].as_str() {
                        Some(next) => cursor = Some(next.to_owned()),
                        None => break,
                    }
                }
                assert_eq!(seen, expected);
            });
    }
}
