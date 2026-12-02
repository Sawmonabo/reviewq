//! The checkpoints the review page hands out: what the page showed, kept in memory for a while,
//! so that a later save marks exactly that handled.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::Revision;

use super::{DecisionRequest, Frontier};
use crate::Error;
use crate::actor::Actor;

/// The most checkpoints kept; the oldest goes first.
const RETAINED_CHECKPOINTS: usize = 1024;
/// How long a checkpoint stays usable.
const MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// The checkpoints handed out and not yet expired, by ID.
#[derive(Default)]
pub(crate) struct Checkpoints {
    entries: HashMap<String, Captured>,
}

impl Checkpoints {
    /// Keeps what the page showed under `id`, for the actor, review and settings revision that
    /// asked.
    pub(super) fn remember(
        &mut self,
        id: String,
        actor: Actor,
        review: ReviewId,
        settings: Revision,
        frontier: Frontier,
    ) -> Result<(), Error> {
        self.entries
            .retain(|_, entry| entry.issued.elapsed() <= MAX_AGE);
        if self.entries.len() >= RETAINED_CHECKPOINTS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.issued)
                .map(|(id, _)| id.clone())
                .ok_or(Error::Internal)?;
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            id,
            Captured {
                actor,
                review,
                settings,
                frontier,
                issued: Instant::now(),
            },
        );
        Ok(())
    }

    /// What the page showed under `id`, when the same actor saves on the same review and
    /// settings revision before it expires; otherwise `Conflict`.
    pub(super) fn resolve(
        &self,
        id: &str,
        actor: &Actor,
        input: &DecisionRequest,
    ) -> Result<Frontier, Error> {
        let captured = self
            .entries
            .get(id)
            .filter(|value| {
                value.issued.elapsed() <= MAX_AGE
                    && value.actor == *actor
                    && value.review == input.review
                    && value.settings == input.expected_settings
            })
            .ok_or(Error::Conflict)?;
        Ok(captured.frontier.clone())
    }
}

/// One checkpoint: who asked, for which review and settings revision, and what the page showed.
struct Captured {
    actor: Actor,
    review: ReviewId,
    settings: Revision,
    frontier: Frontier,
    issued: Instant,
}
