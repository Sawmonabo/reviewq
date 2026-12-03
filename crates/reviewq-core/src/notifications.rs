//! The inbox, desktop notifications, and what changed on a merge request: every notification is
//! recorded here once, read and marked here, and offered to the desktop from here.

use std::future::Future;

use reviewq_platform::desktop::DesktopOutcome;
use reviewq_protocol::api::notifications::{
    InboxView, NotificationDetail, NotificationKind, NotificationPage, NotificationSource,
    StateRequest, StateResult,
};
use reviewq_protocol::ids::{NotificationId, ProviderId, ReviewId, RunId, SessionKey};
use reviewq_store::Schema;
use reviewq_store::events::Topic;

pub(crate) use activity::{collect, observe_head, occurrence_for};
pub use attention::Occurrence;
pub(crate) use attention::record_agent_attention;
pub use desktop::{DesktopClaim, DesktopFallback, DesktopReason, DesktopReceiptState};
pub(crate) use recording::{publish, record_notification, withdraw};

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::{Core, Error};

mod activity;
mod attention;
mod desktop;
mod inbox;
mod recording;

/// The notifications tables: the inbox revision, each notification, the desktop receipts and
/// their members, and what was last seen on each merge request.
pub(crate) const SCHEMA: Schema = Schema::new(
    "notifications",
    &[
        include_str!("notifications/tables.sql"),
        include_str!("notifications/unanswered_popups.sql"),
    ],
);
/// A committed change to what the desktop job should send, which wakes it.
pub const DESKTOP: Topic = Topic::new("notifications.desktop");

/// What notifications does for a caller: the inbox and its items, marking them, and the desktop
/// job's claims.
pub struct Notifications<'a> {
    pub(crate) core: &'a Core,
}

impl Notifications<'_> {
    /// One page of the actor's inbox, from the inbox route's query.
    pub async fn inbox(
        &self,
        actor: Actor,
        view: InboxView,
        limit: Option<u16>,
        cursor: Option<String>,
    ) -> Result<Snapshot<NotificationPage>, Error> {
        inbox::read_page(self.core, actor, view, limit, cursor).await
    }

    /// One notification, even one since dismissed, with its review's context.
    pub async fn item(
        &self,
        actor: Actor,
        id: &str,
    ) -> Result<Snapshot<NotificationDetail>, Error> {
        inbox::read_item(self.core, actor, id).await
    }

    /// Marks the selected notifications read or unread, or dismisses them.
    pub async fn update(
        &self,
        actor: Actor,
        request: StateRequest,
    ) -> Result<Snapshot<StateResult>, Error> {
        inbox::update(self.core, actor, request).await
    }

    /// At start: a claim a stopped service left open is counted shown, with its reason, as its
    /// helper may have shown it.
    pub async fn recover_desktop(&self) -> Result<(), Error> {
        self.core.store().write(desktop::desktop_restart).await
    }

    /// Claims the next notification for the desktop, sends it with `send` while it is still
    /// unread, and records what became of it. False when there was nothing to claim.
    pub async fn dispatch_desktop<F, Sent>(&self, send: F) -> Result<bool, Error>
    where
        F: FnOnce(DesktopClaim) -> Sent,
        Sent: Future<Output = Result<DesktopOutcome, Error>>,
    {
        let Some(claim) = self.core.store().write(desktop::claim_desktop).await? else {
            return Ok(false);
        };
        let Some(current) = self.refresh_desktop_claim(claim.clone()).await? else {
            self.finish_desktop(
                claim,
                DesktopOutcome::NotStarted(DesktopReason::NoLongerUnread.as_str()),
            )
            .await?;
            return Ok(true);
        };
        let result = send(current.clone())
            .await
            .unwrap_or(DesktopOutcome::NotStarted(
                DesktopReason::BridgeUnknown.as_str(),
            ));
        self.finish_desktop(current, result).await?;
        Ok(true)
    }

    /// The claim pointed at an unread member, read again; `None` when no member is unread.
    pub async fn refresh_desktop_claim(
        &self,
        claim: DesktopClaim,
    ) -> Result<Option<DesktopClaim>, Error> {
        self.core
            .store()
            .write(move |tx| desktop::refresh_desktop_claim(tx, &claim))
            .await
    }

    /// When the earliest failed receipt is due again, if one is.
    pub async fn next_desktop_due(&self) -> Result<Option<i64>, Error> {
        self.core
            .store()
            .read(|db| desktop::next_desktop_due(db))
            .await
    }

    async fn finish_desktop(
        &self,
        claim: DesktopClaim,
        result: DesktopOutcome,
    ) -> Result<(), Error> {
        self.core
            .store()
            .write(move |tx| desktop::finish_desktop(tx, &claim, &result))
            .await
    }
}

impl Core {
    pub fn notifications(&self) -> Notifications<'_> {
        Notifications { core: self }
    }
}

/// One notification to record: where it comes from, its occurrence, and what it says.
pub struct Observation {
    pub source: NotificationSource,
    /// The Git hosting provider or the agent; set for those two sources only.
    pub provider: Option<ProviderId>,
    pub occurrence_id: String,
    pub kind: NotificationKind,
    pub review: ReviewId,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub event_ref: Option<String>,
    pub label: String,
    pub occurred_at_ms: i64,
    pub desktop_episode: Option<String>,
}

/// One recorded notification as the inbox reads it.
pub(crate) struct Notification {
    pub(crate) id: NotificationId,
    pub(crate) source: NotificationSource,
    pub(crate) provider: Option<ProviderId>,
    pub(crate) kind: NotificationKind,
    pub(crate) review: ReviewId,
    pub(crate) run: Option<RunId>,
    pub(crate) session: Option<SessionKey>,
    pub(crate) label: String,
    pub(crate) event_ref: Option<String>,
    pub(crate) occurred_at_ms: i64,
    pub(crate) read_at_ms: Option<i64>,
    pub(crate) notified_at_ms: Option<i64>,
    pub(crate) desktop_status: Option<DesktopReceiptState>,
    pub(crate) desktop_reason: Option<DesktopReason>,
}
