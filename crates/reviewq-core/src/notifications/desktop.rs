//! Desktop notifications: the receipt that claims unread notifications for one desktop popup,
//! its moves, the popup's text and link, and how it reaches the desktop when no browser page
//! shows it.

use std::net::SocketAddr;
use std::path::PathBuf;

use reviewq_platform::desktop::windows::{WindowsDesktop, tag};
use reviewq_platform::desktop::{DesktopOutcome, notify_send};
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, ReviewId, RunId, SessionKey};
use reviewq_protocol::labelled;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use url::Url;
use uuid::Uuid;

use super::DESKTOP;
use crate::Error;
use crate::rows::{parse, parsed_optional, text};

/// The most notifications one popup groups.
const MAX_GROUP: u16 = 25;
/// The sends a receipt is claimed for, the first included.
const MAX_SENDS: i64 = 3;
/// How long a failed send waits for each send already made.
const RETRY_STEP_MS: i64 = 60_000;
/// A member of receipt `d` that is unread, not dismissed and not yet sent to the desktop.
const UNREAD_MEMBER: &str = "
    FROM desktop_members m JOIN notifications n USING(notification_id)
    WHERE m.receipt_id=d.receipt_id AND n.read_at_ms IS NULL
      AND n.dismissed=0 AND n.notified_at_ms IS NULL";

labelled!(
    /// Where a desktop receipt stands: claimed for one send, delivered (with a reason when its
    /// helper gave no answer), or failed (perhaps due again).
    DesktopReceiptState {
        Claimed => "claimed",
        Delivered => "delivered",
        Failed => "failed",
    }
);

labelled!(
    /// Why a desktop receipt was not delivered. The inbox reads it back.
    DesktopReason {
        ServiceInterrupted => "service_interrupted",
        NoLongerUnread => "notification_no_longer_unread",
        BridgeUnknown => "notification_bridge_unknown",
        ClientUnavailable => "desktop_client_unavailable",
        ClientFailedToStart => "desktop_client_failed_to_start",
        AcknowledgementUnavailable => "desktop_acknowledgement_unavailable",
        WindowsUnavailable => "windows_notification_unavailable",
        WindowsAcknowledgementUnavailable => "windows_notification_acknowledgement_unavailable",
        BrowserAcknowledgementUnavailable => "browser_notification_acknowledgement_unavailable",
    }
);

/// One claimed receipt: its fence, the notification it shows, and how many unread notifications
/// it groups.
#[derive(Clone)]
pub struct DesktopClaim {
    pub id: String,
    pub fence: u64,
    pub notification: NotificationId,
    pub review: ReviewId,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub kind: NotificationKind,
    pub label: String,
    pub event_count: u16,
}

impl DesktopClaim {
    /// The popup's text: the label without control characters, at most 120 characters, and
    /// the count when it groups more than one notification.
    pub fn body(&self) -> String {
        let label: String = self
            .label
            .chars()
            .filter(|ch| !ch.is_control())
            .take(120)
            .collect();
        if self.event_count > 1 {
            format!("{label}\n{} updates", self.event_count)
        } else {
            label
        }
    }

    /// The browser page that shows the claimed notification in the inbox.
    pub fn link(&self, browser: SocketAddr) -> Url {
        let mut url =
            Url::parse(&format!("http://{browser}/")).expect("a loopback address is a valid URI");
        let id = self.notification.as_str();
        url.query_pairs_mut()
            .append_pair("view", "notifications")
            .append_pair("notificationId", id);
        url.set_fragment(Some(&format!("notification-{id}")));
        url
    }
}

/// How a claim reaches the desktop when no browser page shows it: the Linux notification
/// client, or the Windows sender under WSL. Its links point at the loopback browser address.
pub struct DesktopFallback {
    browser: SocketAddr,
    sender: Sender,
}

impl DesktopFallback {
    /// The Linux notification client at an absolute `executable`.
    pub fn linux(browser: SocketAddr, executable: PathBuf) -> Option<Self> {
        (browser.ip().is_loopback() && executable.is_absolute()).then_some(Self {
            browser,
            sender: Sender::Linux(executable),
        })
    }

    /// The Windows sender.
    pub fn windows(browser: SocketAddr, sender: WindowsDesktop) -> Option<Self> {
        browser.ip().is_loopback().then_some(Self {
            browser,
            sender: Sender::Windows(sender),
        })
    }

    /// Shows the claim on the desktop and says what became of it.
    pub async fn send(&self, claim: &DesktopClaim) -> DesktopOutcome {
        let link = claim.link(self.browser);
        match &self.sender {
            Sender::Linux(executable) => notify_send(executable, &claim.body(), &link).await,
            Sender::Windows(sender) => {
                sender
                    .send(
                        link.as_str(),
                        "ReviewQ",
                        &claim.body(),
                        &tag(claim.review.as_str()),
                    )
                    .await
            }
        }
    }
}

enum Sender {
    Linux(PathBuf),
    Windows(WindowsDesktop),
}

/// At start, every claim a stopped service left open is delivered with its reason: its helper
/// may have shown it, so it is never shown again, and its members are marked sent.
pub(super) fn desktop_restart(tx: &mut WriteTransaction<'_>) -> Result<(), Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    let claimed = DesktopReceiptState::Claimed.as_str();
    tx.execute(
        &format!(
            "UPDATE notifications SET notified_at_ms=?1 WHERE notification_id IN (
               SELECT m.notification_id FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
               WHERE d.state='{claimed}')"
        ),
        [now],
    )?;
    let count = tx.execute(
        &format!(
            "UPDATE desktop_receipts SET state='{delivered}', reason='{interrupted}'
             WHERE state='{claimed}'",
            delivered = DesktopReceiptState::Delivered.as_str(),
            interrupted = DesktopReason::ServiceInterrupted.as_str(),
        ),
        [],
    )?;
    if count != 0 {
        tx.touch(DESKTOP);
        crate::events::record(tx, &[ResourceKey::Notification(None)])?;
    }
    Ok(())
}

/// Claims a failed receipt that is due again, or else a new receipt for the oldest unread
/// notification no receipt holds; `None` when there is neither.
pub(super) fn claim_desktop(tx: &mut WriteTransaction<'_>) -> Result<Option<DesktopClaim>, Error> {
    let db = &**tx;
    let now = unix_millis().ok_or(Error::Internal)?;
    if let Some(receipt) = reclaim_desktop(db, now)? {
        return read_claim(db, &receipt).map(Some);
    }
    let next = db
        .query_row(
            "SELECT n.notification_id,n.review_id,n.desktop_episode FROM notifications n
             WHERE n.read_at_ms IS NULL AND n.dismissed=0
               AND n.notified_at_ms IS NULL AND NOT EXISTS (SELECT 1 FROM desktop_members m WHERE m.notification_id=n.notification_id)
               AND (n.desktop_episode IS NULL OR NOT EXISTS (SELECT 1 FROM desktop_receipts d WHERE d.episode_key=n.desktop_episode))
             ORDER BY n.ordinal LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((notification, review, episode)) = next else {
        return Ok(None);
    };
    let id = Uuid::new_v4().to_string();
    let episode_key = episode
        .clone()
        .unwrap_or_else(|| format!("notification:{notification}"));
    db.execute(
        &format!(
            "INSERT INTO desktop_receipts(receipt_id,episode_key,notification_id,state,fence)
             VALUES(?1,?2,?3,'{claimed}',1)",
            claimed = DesktopReceiptState::Claimed.as_str(),
        ),
        params![id, episode_key, notification],
    )?;
    db.execute(
        "INSERT INTO desktop_members(receipt_id,notification_id)
         SELECT ?1,n.notification_id FROM notifications n
         WHERE n.read_at_ms IS NULL AND n.dismissed=0
           AND n.notified_at_ms IS NULL AND NOT EXISTS (SELECT 1 FROM desktop_members m WHERE m.notification_id=n.notification_id)
           AND ((?2 IS NULL AND n.desktop_episode IS NULL AND n.review_id=?3) OR n.desktop_episode=?2)
         ORDER BY CASE WHEN n.notification_id=?4 THEN 0 ELSE 1 END, n.ordinal LIMIT ?5",
        params![id, episode, review, notification, MAX_GROUP],
    )?;
    read_claim(db, &id).map(Some)
}

/// Points the claim at the member it should show: its own notification while that is still an
/// unread member, else the oldest unread member. `Conflict` when the receipt is no longer this
/// claim; `None` when no member is unread.
pub(super) fn refresh_desktop_claim(
    db: &Connection,
    claim: &DesktopClaim,
) -> Result<Option<DesktopClaim>, Error> {
    let fence = i64::try_from(claim.fence).map_err(|_| Error::Internal)?;
    let claimed = DesktopReceiptState::Claimed.as_str();
    let sql = format!(
        "SELECT (SELECT n.notification_id {UNREAD_MEMBER}
                 ORDER BY (n.notification_id=d.notification_id) DESC, n.ordinal LIMIT 1)
         FROM desktop_receipts d WHERE receipt_id=?1 AND fence=?2 AND state='{claimed}'"
    );
    let representative: Option<String> = db
        .prepare_cached(&sql)?
        .query_row(params![claim.id, fence], |row| row.get(0))
        .optional()?
        .ok_or(Error::Conflict)?;
    let Some(item) = representative else {
        return Ok(None);
    };
    if item != claim.notification.as_str() {
        db.execute(
            &format!(
                "UPDATE desktop_receipts SET notification_id=?2
                 WHERE receipt_id=?1 AND state='{claimed}' AND fence=?3"
            ),
            params![claim.id, item, fence],
        )?;
    }
    read_claim(db, &claim.id).map(Some)
}

/// Records what became of a send: delivered marks every member sent; a failed send is due
/// again while sends remain; the desktop job is woken either way. `Conflict` when the receipt
/// is no longer this claim.
pub(super) fn finish_desktop(
    tx: &mut WriteTransaction<'_>,
    claim: &DesktopClaim,
    outcome: &DesktopOutcome,
) -> Result<(), Error> {
    let db = &**tx;
    let fence = i64::try_from(claim.fence).map_err(|_| Error::Conflict)?;
    let claimed = DesktopReceiptState::Claimed.as_str();
    let fence: i64 = db
        .query_row(
            &format!(
                "SELECT fence FROM desktop_receipts
                 WHERE receipt_id=?1 AND state='{claimed}' AND fence=?2"
            ),
            params![claim.id, fence],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::Conflict)?;
    let now = unix_millis().ok_or(Error::Internal)?;
    let (state, reason, due) = next_receipt_state(outcome, fence, now)?;
    db.execute(
        &format!(
            "UPDATE desktop_receipts SET state=?2,reason=?3,due_at_ms=?4
             WHERE receipt_id=?1 AND state='{claimed}' AND fence=?5"
        ),
        params![
            claim.id,
            state.as_str(),
            reason.map(DesktopReason::as_str),
            due,
            fence
        ],
    )?;
    if state == DesktopReceiptState::Delivered {
        mark_notified(db, &claim.id, now)?;
    }
    tx.touch(DESKTOP);
    crate::events::record(tx, &[ResourceKey::Notification(None)])?;
    Ok(())
}

/// When the earliest failed receipt is due again, by the same test the reclaim uses.
pub(super) fn next_desktop_due(db: &Connection) -> Result<Option<i64>, Error> {
    let sql = format!(
        "SELECT d.due_at_ms FROM desktop_receipts d
         WHERE {due} AND d.due_at_ms IS NOT NULL ORDER BY d.due_at_ms,d.receipt_id LIMIT 1",
        due = due_failed_receipt(),
    );
    Ok(db.query_row(&sql, [], |row| row.get(0)).optional()?)
}

/// What a send's outcome makes of the receipt after `fence` sends: delivered, with its reason
/// when its helper gave no answer; or failed, due again in a minute per send while sends remain
/// and the notification is still unread.
fn next_receipt_state(
    outcome: &DesktopOutcome,
    fence: i64,
    now: i64,
) -> Result<(DesktopReceiptState, Option<DesktopReason>, Option<i64>), Error> {
    Ok(match outcome {
        DesktopOutcome::Delivered(reason) => (
            DesktopReceiptState::Delivered,
            reason.map(parse).transpose()?,
            None,
        ),
        DesktopOutcome::NotStarted(reason) => {
            let reason: DesktopReason = parse(reason)?;
            let due = (fence < MAX_SENDS && reason != DesktopReason::NoLongerUnread)
                .then_some(now.saturating_add(RETRY_STEP_MS * fence));
            (DesktopReceiptState::Failed, Some(reason), due)
        }
    })
}

/// The failed receipt that is due at `now`, oldest due first, claimed again for one more send.
fn reclaim_desktop(db: &Connection, now: i64) -> Result<Option<String>, Error> {
    let sql = format!(
        "SELECT d.receipt_id FROM desktop_receipts d
         WHERE {due} AND d.due_at_ms<=?1
         ORDER BY d.due_at_ms,d.receipt_id LIMIT 1",
        due = due_failed_receipt(),
    );
    let Some(receipt) = db
        .prepare_cached(&sql)?
        .query_row([now], |row| row.get::<_, String>(0))
        .optional()?
    else {
        return Ok(None);
    };
    let changed = db.execute(
        &format!(
            "UPDATE desktop_receipts SET state='{claimed}',fence=fence+1,due_at_ms=NULL,reason=NULL
             WHERE receipt_id=?1 AND state='{failed}'",
            claimed = DesktopReceiptState::Claimed.as_str(),
            failed = DesktopReceiptState::Failed.as_str(),
        ),
        [&receipt],
    )?;
    Ok((changed == 1).then_some(receipt))
}

/// A failed receipt `d` with sends left and a member still unread.
fn due_failed_receipt() -> String {
    format!(
        "d.state='{failed}' AND d.fence<{MAX_SENDS} AND EXISTS(SELECT 1 {UNREAD_MEMBER})",
        failed = DesktopReceiptState::Failed.as_str(),
    )
}

/// Marks every member of a delivered receipt sent to the desktop.
fn mark_notified(db: &Connection, receipt: &str, now: i64) -> Result<(), Error> {
    db.execute(
        "UPDATE notifications SET notified_at_ms=?2
         WHERE notification_id IN (SELECT notification_id FROM desktop_members WHERE receipt_id=?1)",
        params![receipt, now],
    )?;
    Ok(())
}

fn read_claim(db: &Connection, id: &str) -> Result<DesktopClaim, Error> {
    let sql = format!(
        "SELECT d.fence,n.notification_id,n.review_id,n.run_id,n.session_key,n.kind,n.label,
           (SELECT count(*) {UNREAD_MEMBER})
         FROM desktop_receipts d JOIN notifications n USING(notification_id) WHERE d.receipt_id=?1"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query([id])?;
    let row = rows.next()?.ok_or(Error::Internal)?;
    Ok(DesktopClaim {
        id: id.to_owned(),
        fence: u64::try_from(row.get::<_, i64>(0)?).map_err(|_| Error::Internal)?,
        notification: parse(text(row, 1)?)?,
        review: parse(text(row, 2)?)?,
        run: parsed_optional(row, 3)?,
        session: parsed_optional(row, 4)?,
        kind: parse(text(row, 5)?)?,
        label: row.get(6)?,
        event_count: row.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use reviewq_platform::desktop::DesktopOutcome;
    use reviewq_protocol::api::notifications::{
        NotificationAction, NotificationKind, NotificationSource, StateRequest,
    };
    use reviewq_protocol::ids::{NotificationId, ResourceId};
    use reviewq_utils::fs::AbsolutePath;

    use super::DesktopReason;
    use crate::actor::Actor;
    use crate::notifications::{Observation, record_notification};
    use crate::{Core, Error};

    /// A failed desktop send stays due while any notification it groups is unread, even after
    /// the one it showed is read; the retry then shows the next unread one and, delivered, marks
    /// the group sent. A claim left open by a stopped service is delivered with its reason at
    /// start.
    #[test]
    fn a_failed_group_is_retried_until_delivered() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let temp = tempfile::tempdir().unwrap();
                std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let path = AbsolutePath::from_canonical(temp.path().join("n.sqlite3")).unwrap();
                let core = Core::open(crate::Options {
                    database: path,
                    cursor_key: [0; 32],
                    sends_allowed: false,
                    validation: false,
                    stopping: tokio::sync::watch::channel(false).1,
                    agents: &[],
                })
                .await
                .unwrap();
                let recorded = core
                    .store()
                    .write(|tx| {
                        tx.execute(
                            "INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,
                               head_sha,state,updated_at_ms)
                             VALUES('review','https://git.example',1,7,'billing/api','Retries',
                               printf('%040d',0),'open',0)",
                            [],
                        )?;
                        let mut ids = Vec::new();
                        for occurrence in ["first", "second", "third"] {
                            let observation = Observation {
                                source: NotificationSource::Report,
                                provider: None,
                                occurrence_id: occurrence.into(),
                                kind: NotificationKind::ReportReady,
                                review: "review".parse().unwrap(),
                                run: None,
                                session: None,
                                event_ref: None,
                                label: format!("Report {occurrence}"),
                                occurred_at_ms: 1,
                                desktop_episode: (occurrence == "third").then(|| "later".into()),
                            };
                            ids.push(record_notification(tx, observation)?.unwrap());
                        }
                        Ok::<_, Error>(ids)
                    })
                    .await
                    .unwrap();
                let [first, second, third]: [NotificationId; 3] = recorded.try_into().unwrap();
                let notifications = core.notifications();

                let sent = notifications
                    .dispatch_desktop(|claim| async move {
                        assert_eq!((claim.event_count, claim.fence), (2, 1));
                        Ok(DesktopOutcome::NotStarted(
                            DesktopReason::ClientUnavailable.as_str(),
                        ))
                    })
                    .await
                    .unwrap();
                assert!(sent);
                let read = StateRequest {
                    action: NotificationAction::Read,
                    ids: vec![ResourceId::new(first.as_str()).unwrap()],
                };
                notifications
                    .update(Actor::local_operator(), read)
                    .await
                    .unwrap();
                assert!(notifications.next_desktop_due().await.unwrap().is_some());

                core.store()
                    .write(|tx| {
                        tx.execute("UPDATE desktop_receipts SET due_at_ms=0", [])?;
                        Ok::<_, Error>(())
                    })
                    .await
                    .unwrap();
                let expected = second.clone();
                notifications
                    .dispatch_desktop(|claim| async move {
                        assert_eq!(claim.notification, expected);
                        assert_eq!((claim.event_count, claim.fence), (1, 2));
                        Ok(DesktopOutcome::Delivered(None))
                    })
                    .await
                    .unwrap();
                assert_eq!(notifications.next_desktop_due().await.unwrap(), None);

                core.store()
                    .write(move |tx| {
                        tx.execute(
                            "INSERT INTO desktop_receipts(receipt_id,episode_key,notification_id,
                               state,fence) VALUES('open','later',?1,'claimed',1)",
                            [third.as_str()],
                        )?;
                        Ok::<_, Error>(())
                    })
                    .await
                    .unwrap();
                notifications.recover_desktop().await.unwrap();
                let rows = core
                    .store()
                    .read(move |db| {
                        let notified: i64 = db.query_row(
                            "SELECT count(*) FROM notifications WHERE notified_at_ms IS NOT NULL
                               AND notification_id=?1",
                            [second.as_str()],
                            |row| row.get(0),
                        )?;
                        let receipts = db
                            .prepare("SELECT state, reason FROM desktop_receipts ORDER BY fence DESC, receipt_id")?
                            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                            .collect::<Result<Vec<(String, Option<String>)>, _>>()?;
                        Ok::<_, Error>((notified, receipts))
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    rows,
                    (
                        1,
                        vec![
                            ("delivered".into(), None),
                            ("delivered".into(), Some("service_interrupted".into())),
                        ]
                    )
                );
            });
    }
}
