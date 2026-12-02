//! Private inbox occurrences and independent desktop delivery receipts.

mod desktop;
mod native;
pub use desktop::{DesktopClaim, DesktopNotifier, DesktopStore, dispatch_desktop};
use futures_util::future::BoxFuture;
pub use native::{
    DiscoveredChildren, NativeAttention, NativeAttentionStore, NativeChildCursor, NativeOccurrence,
    TrackedNative, poll_native_attention,
};

use reviewq_protocol::api::notifications::{NotificationKind, NotificationSource};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{NotificationId, ReviewId, RunId, SessionKey, TicketKey};
use reviewq_store::events::Topic;

use crate::Error;
use crate::access::Actor;
use crate::events::Snapshot;

pub const MAX_INBOX_PAGE: u16 = 100;
pub const MAX_INBOX_SELECTION: usize = 2000;
/// A committed change to a notification, which wakes the desktop dispatcher.
pub const DESKTOP: Topic = Topic::new("notifications.desktop");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxView {
    Unread,
    All,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationAction {
    Read,
    Unread,
    Dismiss,
}

pub struct Observation {
    pub source: NotificationSource,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxPosition {
    pub scope: [u8; 32],
    pub limit: u16,
    pub view: InboxView,
    pub watermark: i64,
    pub revision: Revision,
    pub occurred_at_ms: i64,
    pub source: NotificationSource,
    pub id: NotificationId,
}

pub struct Notification {
    pub id: NotificationId,
    pub source: NotificationSource,
    pub kind: NotificationKind,
    pub review: ReviewId,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub label: String,
    pub event_ref: Option<String>,
    pub occurred_at_ms: i64,
    pub read_at_ms: Option<i64>,
    pub notified_at_ms: Option<i64>,
    pub desktop_status: Option<String>,
    pub desktop_reason: Option<String>,
}

pub struct InboxPage {
    pub items: Vec<Notification>,
    pub review_contexts: Vec<ReviewContext>,
    pub next: Option<InboxPosition>,
    pub counts: UnreadCounts,
}

/// An exact occurrence from a notification link, even if it has since been dismissed.
pub struct InboxItem {
    pub item: Notification,
    pub review_context: ReviewContext,
    pub dismissed: bool,
}

/// Compact context shared by all occurrences for a review on the same page.
pub struct ReviewContext {
    pub review_id: ReviewId,
    pub title: String,
    pub ticket_title: Option<String>,
    pub project_path: String,
    pub iid: MergeRequestIid,
    pub ticket_keys: Vec<TicketKey>,
    pub our_comments: u64,
    pub unread_replies: u64,
    pub personal_approval: Option<bool>,
}

pub struct InboxChange {
    pub affected: Vec<NotificationId>,
    pub counts: UnreadCounts,
}

pub struct UnreadCounts {
    pub event_count: u64,
    pub mr_count: u64,
}

pub trait InboxStore: Send + Sync {
    fn read_inbox_item(
        &self,
        actor: Actor,
        id: NotificationId,
    ) -> BoxFuture<'_, Result<Snapshot<InboxItem>, Error>>;
    fn read_inbox(
        &self,
        actor: Actor,
        view: InboxView,
        after: Option<InboxPosition>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<InboxPage>, Error>>;
    fn assign_notifications(
        &self,
        actor: Actor,
        action: NotificationAction,
        ids: Vec<NotificationId>,
    ) -> BoxFuture<'_, Result<Snapshot<InboxChange>, Error>>;
}
