//! The arrival rule: whether an input ReviewQ put to an agent reached it. One of five results
//! settles each request, from what the agent's own record shows and what came back:
//!
//! 1. `Arrived`: the agent's record shows the input, or on an agent whose record names no
//!    input, its success reply names the turn.
//! 2. `Retry`: a documented refusal, so the input did not arrive and may be sent again.
//! 3. `Refused`: any other error reply, with the input absent when its turn ended or the
//!    conversation was idle; the agent refused it.
//! 4. `NoProof`: everything else. The input is never sent again; it shows as rejected and is
//!    watched until its definite end, and a late record still makes it arrived.
//! 5. `Pending`: not decided yet; it waits for its reply, its turn's end or its process.

use futures_util::future::BoxFuture;
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::ids::{InputId, TurnId};
use reviewq_protocol::labelled;
use serde_json::Value;

use crate::providers::agents::provider::HostProof;

labelled!(
    /// What proved an arrival.
    ArrivedCause {
        /// The agent's record holds an item with ReviewQ's delivery ID.
        Item => "item",
        /// The agent's success reply named the turn, on a version whose items carry no ID.
        Reply => "reply",
        /// The ReviewQ-origin row of the agent's transcript.
        Row => "row",
    }
);

labelled!(
    /// Why an input that did not arrive may be sent again.
    RetryCause {
        Overloaded => "overloaded",
        ShuttingDown => "shutting_down",
        SteerTurnEnded => "steer_turn_ended",
        Dropped => "dropped",
    }
);

labelled!(
    /// Why the agent refused an input.
    RefusedCause {
        Refused => "refused",
        UnknownConversation => "unknown_conversation",
    }
);

labelled!(
    /// Why nothing proves whether an input arrived.
    NoProofCause {
        NoReply => "no_reply",
        AbsentAtTurnEnd => "absent_at_turn_end",
        InterruptedAbsent => "interrupted_absent",
        ServerGone => "server_gone",
        UnknownConversation => "unknown_conversation",
        /// The person took a queued prompt back.
        Removed => "removed",
        /// The agent's process exited with the prompt still queued.
        ExitQueued => "exit_queued",
        /// Nothing can tell whether the agent's process ended.
        ProcessUnprovable => "process_unprovable",
        ProcessGone => "process_gone",
    }
);

/// The result of the arrival rule for one request.
#[derive(Clone, Debug, PartialEq)]
pub enum Arrival {
    Arrived {
        input: ArrivedInput,
        cause: ArrivedCause,
    },
    Retry {
        cause: RetryCause,
        reply: Option<ErrorReply>,
    },
    Refused {
        cause: RefusedCause,
        reply: Option<ErrorReply>,
    },
    NoProof {
        cause: NoProofCause,
        reply: Option<ErrorReply>,
    },
    /// Not decided yet: `turn` is the turn whose end decides, once known.
    Pending { turn: Option<TurnId> },
}

/// Where an input arrived: its turn, and its ID in the agent's record when the record names
/// one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArrivedInput {
    pub turn_id: TurnId,
    pub entry_id: Option<InputId>,
}

/// An error reply's JSON-RPC `code` and `data`.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorReply {
    pub code: i64,
    pub data: Option<Value>,
}

/// What came back for a written request.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentReply {
    /// A success reply, with the turn it names. `proves_arrival` on an agent version whose
    /// record carries no input ID, where the reply is the proof.
    Accepted {
        turn: Option<TurnId>,
        proves_arrival: bool,
    },
    Error(ErrorReply),
    /// The connection ended before the reply.
    None,
}

/// A request written to the agent, whose reply comes later. Its slot is free once it is
/// written; the reply is held by the dispatch loop's reply set.
pub struct Written {
    /// The running turn a steer went into.
    pub turn: Option<TurnId>,
    /// The agent's server process that holds the request, when it can be read.
    pub server: Option<ProcessIdentity>,
    /// The reply, or `AgentReply::None` at the connection's end.
    pub reply: BoxFuture<'static, AgentReply>,
}

/// How a direct send ended: before anything was written, or written with its reply to come.
pub enum Dispatched {
    Ended(super::DeliveryObservation),
    Written(Written),
}

/// What a read that settles a written message knows of it.
#[derive(Clone, Debug, PartialEq)]
pub struct SettleRead {
    /// The turn whose end decides: the running turn a steer went into, or the turn a success
    /// reply named. `None` for a `turn/start` whose reply never came.
    pub turn: Option<TurnId>,
    /// The agent's server process that held the request.
    pub server: Option<ProcessIdentity>,
    /// The message is rejected without proof and watched for a late record.
    pub watching: bool,
    /// Within the first look after the reply: only the latest turn is read.
    pub latest_only: bool,
    /// What the reads before this one handed on.
    pub next: NextRead,
}

/// What a read of a written message hands the next read of it: the error reply the reads
/// follow, and how far its search of the agent's record got, in the agent's own terms. Kept
/// with the message until it settles; each new send starts it afresh.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NextRead {
    pub reply: Option<ErrorReply>,
    /// The newest part of the record the search covered.
    pub head: Option<String>,
    /// Where the search goes on.
    pub cursor: Option<String>,
    /// The search reached the start of what it searches.
    pub complete: bool,
}

/// What the request facts and the reply give before any read: the arrival for a success reply
/// that proves it, `Pending` for any other success or no reply, and `None` for an error reply,
/// which a read decides.
pub fn from_reply(written_turn: Option<&TurnId>, reply: &AgentReply) -> Option<Arrival> {
    match reply {
        AgentReply::Accepted {
            turn: Some(turn),
            proves_arrival: true,
        } => Some(Arrival::Arrived {
            input: ArrivedInput {
                turn_id: turn.clone(),
                entry_id: None,
            },
            cause: ArrivedCause::Reply,
        }),
        AgentReply::Accepted { turn, .. } => Some(Arrival::Pending {
            turn: turn.clone().or_else(|| written_turn.cloned()),
        }),
        AgentReply::None => Some(Arrival::Pending {
            turn: written_turn.cloned(),
        }),
        AgentReply::Error(_) => None,
    }
}

/// The arrival rule for a launch, which has no plugin `submit` and no queue to restore, so no
/// watch follows it: arrived once the launched session's transcript holds the launch prompt's
/// row, `row`; without one, ended without proof once its process is proven gone, and waiting
/// until then. Which session was launched is the caller's to prove.
pub fn launch_arrival(row: Option<ArrivedInput>, host: HostProof) -> Arrival {
    match (row, host) {
        (Some(input), _) => Arrival::Arrived {
            input,
            cause: ArrivedCause::Row,
        },
        (None, HostProof::Gone) => Arrival::NoProof {
            cause: NoProofCause::ProcessGone,
            reply: None,
        },
        (None, HostProof::Running | HostProof::Unknown) => Arrival::Pending { turn: None },
    }
}
