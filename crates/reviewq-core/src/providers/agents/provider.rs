//! The agent contract: what core asks of each agent, and the values only those calls carry.

use crate::history::FilePosition;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::transcript::LiveTranscript;

/// One agent, built once and shared by every caller. An ability only some agents have is an
/// optional part, and `None` is the answer core acts on.
pub trait AgentProvider: Send + Sync {
    fn descriptor(&self) -> &'static AgentDescriptor;

    /// The reads of an agent that serves its transcript through its own connection.
    fn live_transcript(&self) -> Option<&dyn LiveTranscript> {
        None
    }
}

/// Where a session's transcript file stood before a polled message was handed over, so that
/// the message can be found after it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptAnchor {
    pub source_generation: String,
    pub file: FilePosition,
}
