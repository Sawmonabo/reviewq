use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{ReviewId, TicketKey};

use super::ReviewSource;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::issue_trackers::provider::TicketIdentity;

pub struct TrackReview {
    pub settings: Revision,
    pub before: EventCursor,
    pub review: ReviewSource,
    pub tickets: Vec<TicketIdentity>,
}

pub struct TrackedReviewReceipt {
    pub id: ReviewId,
    pub review: ReviewSource,
}

#[derive(Eq, PartialEq)]
pub struct TicketAuthority {
    pub settings: Revision,
    pub estimate_fields: Vec<String>,
}

pub trait TrackingStore: Send + Sync {
    fn track(
        &self,
        actor: Actor,
        input: TrackReview,
    ) -> BoxFuture<'_, Result<Snapshot<TrackedReviewReceipt>, Error>>;
    fn ticket_authority(
        &self,
        actor: Actor,
        key: TicketKey,
    ) -> BoxFuture<'_, Result<Snapshot<TicketAuthority>, Error>>;
}
