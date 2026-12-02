//! What the change stream watches: the live transcript's signals and stamp.

use reviewq_protocol::ids::{InputId, TurnId};

/// Read-only live evidence for a selected transcript. Durable pages remain authoritative.
#[derive(Clone)]
pub enum LiveSignal {
    AssistantDelta {
        turn: TurnId,
        entry: InputId,
        offset: u64,
        text: String,
    },
    Completed,
    Reset,
}

#[derive(Clone, Eq, PartialEq)]
pub struct LiveStamp {
    pub generation: String,
    pub tail: Option<String>,
}
