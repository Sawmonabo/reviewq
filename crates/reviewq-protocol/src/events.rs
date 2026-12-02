//! Durable SSE event bodies and the resource keys they carry. The cursor is sent separately as
//! the SSE id.

use std::borrow::Cow;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

use crate::ids::{NotificationId, ResourceId, ReviewId, RunId, SessionKey, TicketKey};
use crate::labelled;

/// The most keys one committed journal row, and so one `invalidate` event, carries.
pub const MAX_INVALIDATION_KEYS: usize = 32;

labelled!(ResourceKind {
    Queue => "queue",
    QueueSync => "queue_sync",
    Review => "review",
    Run => "run",
    Session => "session",
    History => "history",
    Changes => "changes",
    Discussions => "discussions",
    Report => "report",
    Action => "action",
    Followup => "followup",
    Ticket => "ticket",
    Notification => "notification",
    Settings => "settings",
});

labelled!(
    /// A terminal replay condition requiring authoritative reads before subscribing again.
    ResetReason {
        CursorExpired => "cursor_expired",
        CursorAhead => "cursor_ahead",
        StreamLag => "stream_lag",
    }
);

/// A resource or resource family to reload. No content belongs in a key. It is written as
/// `{kind, id}`, with the ID left out for a whole family.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ResourceKey {
    Queue,
    QueueSync,
    Review(Option<ReviewId>),
    Run(Option<RunId>),
    Session(Option<SessionKey>),
    History(Option<SessionKey>),
    Changes(Option<ReviewId>),
    Discussions(Option<ReviewId>),
    Report(Option<RunId>),
    Action(Option<RunId>),
    Followup(Option<ReviewId>),
    Ticket(Option<TicketKey>),
    Notification(Option<NotificationId>),
    Settings,
}

impl ResourceKey {
    /// The family this key reloads.
    pub fn kind(&self) -> ResourceKind {
        match self {
            Self::Queue => ResourceKind::Queue,
            Self::QueueSync => ResourceKind::QueueSync,
            Self::Review(_) => ResourceKind::Review,
            Self::Run(_) => ResourceKind::Run,
            Self::Session(_) => ResourceKind::Session,
            Self::History(_) => ResourceKind::History,
            Self::Changes(_) => ResourceKind::Changes,
            Self::Discussions(_) => ResourceKind::Discussions,
            Self::Report(_) => ResourceKind::Report,
            Self::Action(_) => ResourceKind::Action,
            Self::Followup(_) => ResourceKind::Followup,
            Self::Ticket(_) => ResourceKind::Ticket,
            Self::Notification(_) => ResourceKind::Notification,
            Self::Settings => ResourceKind::Settings,
        }
    }

    /// The one resource this key reloads, or `None` for a whole family.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Queue | Self::QueueSync | Self::Settings => None,
            Self::Review(id) | Self::Changes(id) | Self::Discussions(id) | Self::Followup(id) => {
                id.as_ref().map(ReviewId::as_str)
            }
            Self::Run(id) | Self::Report(id) | Self::Action(id) => id.as_ref().map(RunId::as_str),
            Self::Session(id) | Self::History(id) => id.as_ref().map(SessionKey::as_str),
            Self::Ticket(id) => id.as_ref().map(TicketKey::as_str),
            Self::Notification(id) => id.as_ref().map(NotificationId::as_str),
        }
    }
}

impl Serialize for ResourceKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let id = self.id();
        let mut key = serializer.serialize_struct("ResourceKey", 1 + usize::from(id.is_some()))?;
        key.serialize_field("kind", &self.kind())?;
        if let Some(id) = id {
            key.serialize_field("id", id)?;
        } else {
            key.skip_field("id")?;
        }
        key.end()
    }
}

impl schemars::JsonSchema for ResourceKey {
    fn schema_name() -> Cow<'static, str> {
        "ResourceKey".into()
    }

    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::ResourceKey").into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let kind = generator.subschema_for::<ResourceKind>();
        let id = generator.subschema_for::<ResourceId>();
        schemars::json_schema!({
            "type": "object",
            "properties": {
                "kind": kind,
                "id": id,
            },
            "required": ["kind"],
            "description": "Reload one resource or the whole family when its ID is omitted.",
        })
    }
}

/// The bounded invalidation keys of one committed journal row, sent as an `invalidate` event.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[schemars(description = "Bounded resource descriptors for an `invalidate` event.")]
pub struct Invalidation {
    #[schemars(length(min = 1, max = 32))]
    resources: Box<[ResourceKey]>,
}

impl Invalidation {
    /// The row's keys, or `None` for no key or more than `MAX_INVALIDATION_KEYS`.
    pub fn new(keys: Vec<ResourceKey>) -> Option<Self> {
        (1..=MAX_INVALIDATION_KEYS)
            .contains(&keys.len())
            .then(|| Self {
                resources: keys.into_boxed_slice(),
            })
    }

    pub fn keys(&self) -> &[ResourceKey] {
        &self.resources
    }
}

/// The terminal `reset` event body. A reset has no SSE id.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ResetEvent {
    pub reason: ResetReason,
}
