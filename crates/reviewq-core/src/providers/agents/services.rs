//! What an agent may call back: the handles core gives an agent when it builds it, and what
//! start-up found for it. Each handle runs its work inside core's own reads and writes, and
//! none keeps core open.

use std::path::PathBuf;
use std::sync::Weak;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::TurnId;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::calls::StopCheckReply;
use reviewq_store::WriteTransaction;
use rusqlite::Transaction;
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::installer::InstallContext;
use crate::providers::agents::provider::TranscriptAnchor;
use crate::sessions::readiness::ReadyWorkflow;
use crate::sessions::{
    AgentWrite, DeliveryClaim, HeldQuestion, HookContext, HookSession, LeaseAck, LeaseOffer,
    LeaseOutcome, LeaseSend, PermissionChange, PermissionPresence, PolledMessage, PresenceEvent,
    PresenceGeneration, PresenceReply, PresenceReport, PresenceSteps, ProvenSubagent, TurnResult,
};
use crate::transcripts::TranscriptSession;
use crate::{Core, Result, WeakCore};

/// What an agent is built with.
pub struct AgentServices {
    /// Core while it is open, which implements `SessionCallbacks`, `Presence`, `Polling`,
    /// `QuestionCallbacks` and `ReportCallbacks`. An agent upgrades it for each request and
    /// keeps only this.
    pub core: WeakCore,
    /// The one way in for a tool call, which start-up and the router hold.
    pub tools: Weak<dyn ToolDispatch>,
    pub store: AgentStore,
    pub runtime: AgentRuntime,
}

/// What start-up found for one agent, before core opened.
pub struct AgentRuntime {
    /// The agent's program: its configured command, else its name in `~/.local/bin`. `None` in a
    /// validation run.
    pub command: Option<PathBuf>,
    /// The agent's home folder, when it is a folder. `None` in a validation run.
    pub home: Option<PathBuf>,
    /// The WSL distribution a Windows terminal opens a session in.
    pub wsl_distribution: Option<String>,
    /// The installed service's context of the agent's install steps; `None` for a foreground
    /// or validation run.
    pub installed: Option<InstallContext>,
    /// Turns true when the service begins to stop.
    pub shutdown: watch::Receiver<bool>,
}

/// The store's ordinary read and write, handed to an agent for the rows of its own tables.
/// `Unavailable` once core is gone.
#[derive(Clone)]
pub struct AgentStore(WeakCore);

impl AgentStore {
    pub fn new(core: &Core) -> Self {
        Self(core.downgrade())
    }

    /// One read in the store's read transaction.
    pub async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    {
        self.0.upgrade()?.store().read(f).await
    }

    /// One write in the store's write transaction; what it changed is announced after commit.
    pub async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTransaction<'_>) -> Result<T> + Send + 'static,
    {
        self.0.upgrade()?.store().write(f).await
    }
}

/// The one way in for an agent's tool call, which the dispatcher implements.
pub trait ToolDispatch: Send + Sync {
    /// Runs the managing tool call `tool` for `actor`, in its place among the tool calls and
    /// within its deadline from `arrived`; its result's JSON text, within the managing bound.
    fn manage(
        &self,
        actor: Actor,
        tool: Tool,
        input: Map<String, Value>,
        arrived: Instant,
    ) -> BoxFuture<'_, Result<Box<RawValue>>>;
}

/// Sessions an agent's own routes report: launches waiting to be claimed and subagents.
pub trait SessionCallbacks: Send + Sync {
    /// Whether a launch of the context's agent made in the last 30 seconds, in the context's
    /// folder and home folder, may still become the context's session, which no run links yet.
    /// Each launch there with no session is read once more from the agent's list.
    fn pending_launch(&self, context: HookContext) -> BoxFuture<'_, Result<bool>>;

    fn record_subagent(&self, lead: LeadTarget, child: ProvenSubagent)
    -> BoxFuture<'_, Result<()>>;
}

/// A session's presence: the reports of the agent's plugin, its turns and events, and what
/// core holds of it. Each write takes the agent's own half as an `AgentWrite` it runs inside.
pub trait Presence: Send + Sync {
    /// Records that the lead's turn finished; `write` clears the agent's own copy of the
    /// turn's permission prompt.
    fn record_turn(
        &self,
        lead: LeadTarget,
        result: TurnResult,
        write: AgentWrite<()>,
    ) -> BoxFuture<'_, Result<()>>;

    /// Whether the lead at `target` has a live presence; `None` when its agent reports none.
    fn presence_live(
        &self,
        actor: Actor,
        target: SessionTarget,
    ) -> BoxFuture<'_, Result<Option<bool>>>;

    /// Stores the presence's generation as ended, as an agent's process that is proven dead
    /// leaves it, and announces the change. A newer generation stored since stays.
    fn end(&self, presence: PresenceGeneration) -> BoxFuture<'_, Result<()>>;

    fn event(&self, lead: LeadTarget, event: PresenceEvent) -> BoxFuture<'_, Result<()>>;

    /// A permission prompt the agent reports; `write` stores it in the agent's own row.
    fn permission(
        &self,
        lead: LeadTarget,
        write: AgentWrite<PermissionChange, PermissionPresence>,
    ) -> BoxFuture<'_, Result<()>>;

    /// One report of the lead's presence, with the agent's own steps run inside its write.
    fn report(
        &self,
        lead: LeadTarget,
        report: PresenceReport,
        steps: PresenceSteps,
    ) -> BoxFuture<'_, Result<Snapshot<PresenceReply>>>;
}

/// Leases on the messages a polling agent's plugin asks for.
pub trait Polling: Send + Sync {
    /// The message offered to `generation` of the plugin of `lead`, whose transcript is
    /// `session`, if any. It also settles the lease left open before it: a hand-over past its
    /// claim time is held, one a reloaded plugin cannot report is read from the transcript,
    /// and a message rejected without proof is no longer watched once the next is offered.
    fn offer(
        &self,
        lead: LeadTarget,
        session: TranscriptSession,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<LeaseOffer>>>;

    /// The offered lease and its message, as the plugin's check reads it.
    fn lease(&self, lead: LeadTarget, offer: LeaseOffer) -> BoxFuture<'_, Result<LeaseSend>>;

    /// Authorizes the offered lease at `anchor`, where the transcript stood before the message
    /// is handed over, when the ready settings are still `checked`.
    fn authorize_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        anchor: TranscriptAnchor,
        checked: Option<ReadyWorkflow>,
    ) -> BoxFuture<'_, Result<DeliveryClaim>>;

    /// The plugin's check before it hands the offered message over: the readiness the message
    /// needs, where the lead's transcript stands, and the message with its report reference
    /// and settings.
    fn authorize<'a>(
        &'a self,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
    ) -> BoxFuture<'a, Result<PolledMessage>>;

    /// Whether `ack` repeats how the lease already finished.
    fn replay_lease(
        &self,
        lead: LeadTarget,
        offer: LeaseOffer,
        ack: LeaseAck,
    ) -> BoxFuture<'_, Result<bool>>;

    /// How the plugin's send of the leased message ended; a start is first found in the lead's
    /// transcript.
    fn finish(
        &self,
        lead: LeadTarget,
        session: TranscriptSession,
        offer: LeaseOffer,
        outcome: LeaseOutcome,
    ) -> BoxFuture<'_, Result<()>>;
}

/// Questions an agent's hook holds open until they are answered.
pub trait QuestionCallbacks: Send + Sync {
    fn fence(
        &self,
        lead: LeadTarget,
        address: HeldQuestion,
        invalidate: bool,
    ) -> BoxFuture<'_, Result<()>>;
}

/// What an agent's hooks ask of the session's review: whether a turn may end, and the
/// reminder after compaction.
pub trait ReportCallbacks: Send + Sync {
    /// May this conversation's turn end? `turn` is the turn that is ending, when the hook names
    /// it, and `stop_hook_active` says this stop follows a block. `StopCheckReply::block(text)`
    /// keeps the turn open with the text the model reads.
    fn stop_check(
        &self,
        session: HookSession,
        turn: Option<TurnId>,
        stop_hook_active: bool,
    ) -> BoxFuture<'_, Result<StopCheckReply>>;

    /// The reminder after compaction; `None` when the conversation leads no run.
    fn reminder(&self, session: HookSession) -> BoxFuture<'_, Result<Option<String>>>;
}
