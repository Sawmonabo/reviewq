//! Agent sessions: linking a lead, its presence, delivery of messages to it, its questions,
//! recovery and interrupts, and the ports each agent provides for them.

use std::sync::Arc;

use reviewq_protocol::ids::{AgentSessionId, ProviderId};
use reviewq_store::events::Topic;
use reviewq_store::{Schema, SqlFunctions};
use reviewq_utils::fs::AbsolutePath;

use crate::Core;
use crate::sessions::presence::watch::PresenceWatch;

pub use arrival::{
    AgentReply, Arrival, ArrivedCause, ArrivedInput, Dispatched, ErrorReply, NextRead,
    NoProofCause, RefusedCause, RetryCause, SettleRead, Written,
};
pub use delivery::{
    DELIVERY_LIMIT, DeliveryClaim, DeliveryObservation, DeliveryOutcome, DeliveryReceipt,
    DeliveryRecoveryCursor, DeliveryReport, DeliveryState, DeliveryWork, DispatchGuard,
    FollowupResume, ObservedInput, RecoverableDelivery, ReplyWait, WrittenTo, deliver_one,
};
pub use linking::{
    HookSession, ProvenLink, RegisterLead, Registration, SelectedLead, ensure_lead, lead_for_run,
    lead_of_registered_session, link_proven, run_lead, runs_with_subagent, subagent_recordings,
};
pub use messages::{
    MAX_MESSAGE_HISTORY_PAGE, MessageAttachment, MessageBody, MessageHistory, MessagePosition,
    MessagePurpose, MessageReplay, RecordedMessage, RecordedPurpose, ReportQuote, ReportRef,
    SubmitMessage, display_message_id,
};
pub use polling::{
    LeaseAck, LeaseOffer, LeaseOutcome, LeaseSend, PolledMessage, PollingLeaseState, fresh,
    settle_unattended,
};
pub use presence::watch::WATCH_TICK;
pub use presence::{
    AgentPresence, AgentWrite, PermissionChange, PermissionPresence, PresenceCheck, PresenceEvent,
    PresenceGeneration, PresenceReply, PresenceReport, PresenceRow, PresenceSteps, ProofFacts,
    StoredPresence, StoredReport, proof_facts, stored_presence,
};
pub use questions::{
    AsyncQuestionDispatch, ObservedAgentQuestion, Question, QuestionAccess, QuestionAdmission,
    QuestionAnchor, QuestionAnswer, QuestionForm, QuestionKey, QuestionOption, QuestionReceipt,
    Submission, answer_digest, request_id, visible,
};
pub use session_state::{SessionActivity, SessionMetadata, SessionState};
pub use subagents::ProvenSubagent;
pub use turns::{HeldQuestion, TurnResult};

pub(crate) use callbacks::tracked_sessions;
pub(crate) use delivery::Settled;
pub(crate) use linking::{ReadScope, authorize_run, review_runs, scope, session_in_run};

pub mod arrival;
mod callbacks;
mod delivery;
pub mod interrupt;
pub(crate) mod linking;
pub mod messages;
pub(crate) mod polling;
pub(crate) mod presence;
pub mod questions;
pub mod readiness;
pub mod recovery;
mod run_detail;
pub(crate) mod session_state;
pub(crate) mod subagents;
pub mod terminal;
mod turns;
pub(crate) mod unused_run;

/// Maximum size of a startup delivery scan page.
pub const MAX_RECOVERY_LIMIT: u16 = 128;
/// A committed change to the delivery outbox, which wakes the delivery dispatcher.
pub const DELIVERY: Topic = Topic::new("hosts.delivery");
/// The sessions feature's tables, view and indexes.
pub(crate) const SCHEMA: Schema = Schema::new(
    "sessions",
    &[
        include_str!("sessions/tables.sql"),
        include_str!("sessions/arrival_rule.sql"),
        include_str!("sessions/settling.sql"),
        include_str!("sessions/interrupt_ends.sql"),
    ],
);

/// What sessions does for a caller: the routes' and the agent tools' bodies, over the running
/// core.
#[derive(Clone, Copy)]
pub struct Sessions<'a> {
    core: &'a Core,
}

/// The sessions feature's memory: the presence watch, made before the store opens its
/// connections, behind the SQL functions every connection registers.
pub(crate) struct State {
    pub(crate) presence: Arc<PresenceWatch>,
    pub(crate) stops: interrupt::OpenStops,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            presence: Arc::new(PresenceWatch::start()),
            stops: interrupt::OpenStops::new(),
        }
    }

    /// Registers `reviewq_presence_live` and `reviewq_presence_gone` over this watch.
    pub(crate) fn sql_functions(&self) -> SqlFunctions {
        let watch = Arc::clone(&self.presence);
        Arc::new(move |connection| presence::watch::register(connection, &watch))
    }
}

impl Core {
    pub fn sessions(&self) -> Sessions<'_> {
        Sessions { core: self }
    }
}

/// The session an agent's hook names: its agent, its ID, its home folder, its folder and, when
/// the hook names it, its transcript.
pub struct HookContext {
    pub provider: ProviderId,
    pub session_id: AgentSessionId,
    pub agent_home: AbsolutePath,
    pub cwd: AbsolutePath,
    pub transcript: Option<AbsolutePath>,
}
