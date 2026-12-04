//! The agent contract: what core asks of each agent, and the values only those calls carry.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::api::sessions::{QuestionState, TerminalHandoff};
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, InputId, SessionKey, TurnId};
use reviewq_protocol::tools::calls::CallerBinding;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::Result;
use crate::launch::{LaunchCheck, LaunchInput, LaunchOutcome, LaunchProgress, LaunchRead};
use crate::notifications::Occurrence;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::{AgentBinding, AgentIdentity};
use crate::providers::agents::routes::{HeaderMap, Route};
use crate::providers::agents::services::{AgentStore, Presence};
use crate::providers::agents::transcript::{LiveTranscript, TranscriptFormat};
use crate::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use crate::sessions::readiness::{Readiness, ReadinessCheck, ReadyWorkflow};
use crate::sessions::recovery::{AgentFailure, Candidate, RecoveryAuthorization};
use crate::sessions::{
    ArrivedInput, DeliveryObservation, DispatchGuard, Dispatched, MessageBody,
    ObservedAgentQuestion, PresenceGeneration, QuestionAccess, QuestionAnswer, QuestionForm,
    QuestionReceipt, ReportRef, SessionActivity, SessionMetadata, SettleRead,
};
use crate::settings::Skill;
use crate::transcripts::{FilePosition, TranscriptSession};

/// One agent, built once and shared by every caller, and registered whether or not this
/// installation has it. An ability only some agents have is an optional part, and `None` is
/// the answer core acts on. An agent that is not present fills the same parts as a present
/// one, and they answer `Unavailable`.
pub trait AgentProvider: Send + Sync {
    fn descriptor(&self) -> &'static AgentDescriptor;

    /// The agent is set up here: its home folder is, and for an agent built only with its
    /// program, the program too. Readiness, questions, links and presence ask it.
    fn present(&self) -> bool;

    /// Its program is set and found, with its home folder. The interrupt, launch and the
    /// terminal ask it.
    fn has_program(&self) -> bool;

    /// Who made a tool call, whether a lead is ready for a message, and the terminal.
    fn sessions(&self) -> &dyn AgentSessions;

    /// Models, skills and starting a session. Without the program, the models and skills
    /// answer `PreconditionFailed`; a caller refuses the launch form and the launch by asking
    /// `has_program` before anything is saved.
    fn launcher(&self) -> &dyn AgentLauncher;

    /// The questions a session asks.
    fn questions(&self) -> &dyn AgentQuestions;

    /// Stopping a session's turn. Without the program it answers `Unavailable`.
    fn interrupts(&self) -> &dyn AgentInterrupts;

    /// The format of its own transcript files, whether or not it is set up here.
    fn transcript(&self) -> &'static dyn TranscriptFormat;

    /// Sending a message now, for an agent ReviewQ sends to directly.
    fn direct_send(&self) -> Option<&dyn DirectSend> {
        None
    }

    /// Handing a message over, for an agent whose plugin asks ReviewQ for it.
    fn polled_send(&self) -> Option<&dyn PolledSend> {
        None
    }

    /// Trusting ReviewQ's hooks, for an agent that must be told to.
    fn hook_trust(&self) -> Option<&dyn HookTrust> {
        None
    }

    /// Polling a session for what needs the person's attention.
    fn attention(&self) -> Option<&dyn AttentionPoll> {
        None
    }

    /// Resuming a session after a usage or capacity limit.
    fn recovery(&self) -> Option<&dyn LostSessionRecovery> {
        None
    }

    /// The reads of an agent that serves its transcript through its own connection.
    fn live_transcript(&self) -> Option<&dyn LiveTranscript> {
        None
    }

    /// Checking that a request comes from the agent's own plugin, for a route another owner
    /// serves, such as the action routes for the agent's lead.
    fn request_proof(&self) -> Option<&dyn RequestProof> {
        None
    }

    /// The routes its hooks, plugin and install steps call, which the service mounts once.
    /// An agent that is not present declares the same routes.
    fn routes(&self) -> Vec<Route>;
}

/// The agent's sessions: who made a tool call, whether a lead may be sent a message now, and
/// how a session is reopened in a terminal.
pub trait AgentSessions: Send + Sync {
    /// Reads who made a tool call from `claim` alone, with no lookup. `Forbidden` when the
    /// claim names no caller or no call, `InvalidRequest` when an ID in it does not parse.
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup>;

    /// Checks that the session `session` exists here and reads its binding, state and
    /// metadata. `Unavailable` when the agent cannot be asked.
    fn prove(&self, session: AgentSessionId) -> BoxFuture<'_, Result<SessionProof>>;

    /// Whether ReviewQ may send `lead` a message now (`Dispatch`) or start a follow-up check
    /// (`Followup`), with the exact settings of its last turn, without starting a turn.
    fn readiness<'a>(
        &'a self,
        lead: &'a LeadTarget,
        check: ReadinessCheck,
    ) -> BoxFuture<'a, Result<Readiness>>;

    /// Whether `turn` ended with the session idle.
    fn ended_and_idle<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: &'a TurnId,
    ) -> BoxFuture<'a, Result<bool>>;

    /// The tool call `call` still running in the lead's session, in `turn` when one is named.
    fn verify_active_call<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: Option<&'a TurnId>,
        call: &'a str,
    ) -> BoxFuture<'a, Result<ActiveCall>>;

    /// The command that reopens `session` in a terminal, opened in one when `open` asks, or
    /// what the reviewer must do instead. Core has already checked the session and that the
    /// agent has its program.
    fn terminal<'a>(
        &'a self,
        session: &'a TranscriptSession,
        open: bool,
    ) -> BoxFuture<'a, Result<TerminalHandoff>>;

    /// The end of the presences the agent's plugin reported, for an agent whose plugin reports
    /// presence. It holds nothing, so it answers whether or not the agent is set up here.
    fn host_expiry(&self) -> Option<&dyn HostExpiry> {
        None
    }
}

/// The models and skills a launch offers, and starting the session.
pub trait AgentLauncher: Send + Sync {
    /// The models and efforts the launch form offers for `checkout`.
    fn models(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>>>;

    /// The skills the agent offers in `checkout`.
    fn skills(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>>>;

    /// The prompt that runs `skill`, with `args` when the person gave any.
    fn skill_prompt(&self, skill: &str, args: Option<&str>) -> String;

    /// Starts a session, checking `progress` at each step that cannot be undone.
    fn launch(&self, input: LaunchInput, progress: LaunchProgress) -> BoxFuture<'_, LaunchOutcome>;

    /// What the agent's own record shows of an attempt the settling task holds, as `check`
    /// asks.
    fn settle_launch(&self, check: LaunchCheck) -> BoxFuture<'_, LaunchRead>;

    /// What the agent's list of sessions shows of each of `checks`, in order, at a session's
    /// registration: an agent that keeps a list reads it once for all of them, and any other
    /// answers each as `settle_launch` does.
    fn settle_listed(&self, checks: Vec<LaunchCheck>) -> BoxFuture<'_, Vec<LaunchRead>> {
        Box::pin(async move {
            let mut reads = Vec::with_capacity(checks.len());
            for check in checks {
                reads.push(self.settle_launch(check).await);
            }
            reads
        })
    }
}

/// The questions a session asks, and answering them.
pub trait AgentQuestions: Send + Sync {
    /// Whether this session's questions can be read here.
    fn supports_questions(&self, identity: &AgentIdentity) -> bool;

    /// The open questions, from `request` when the caller names one.
    fn questions(
        &self,
        access: QuestionAccess,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>>>;

    fn answer_question(&self, answer: QuestionAnswer) -> BoxFuture<'_, Result<QuestionForm>>;

    /// What the session's record shows of the stored answer `receipt`, once the carrier that
    /// wrote it ended: `Answered` when it holds the answer's output, else `Closed`.
    fn settle_answer(
        &self,
        access: QuestionAccess,
        receipt: QuestionReceipt,
    ) -> BoxFuture<'_, QuestionState>;
}

/// Stopping a session's turn. The claim holds the turn and, for an agent launched as a job,
/// the job.
pub trait AgentInterrupts: Send + Sync {
    /// The turn an interrupt of `lead` would stop, if any. `running` is the turn the session's
    /// presence shows running, read with the lead; an agent that reports its presence answers
    /// it.
    fn interruptible_turn(
        &self,
        lead: LeadTarget,
        running: Option<TurnId>,
    ) -> BoxFuture<'_, Result<Option<TurnId>>>;

    /// Stops the claimed turn: its end, or `None` while the end is still to be read.
    fn interrupt(&self, guard: InterruptGuard) -> BoxFuture<'_, Result<Option<InterruptState>>>;

    /// Reads the open stop `claim` once for the settling task: its end, or `None` to read it
    /// again at the task's pace. `session` is the lead's transcript.
    fn settle_interrupt(
        &self,
        claim: InterruptClaim,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<Option<InterruptState>>>;
}

/// Sending a message to a session now.
pub trait DirectSend: Send + Sync {
    /// Sends `body`: written, with its reply to come, or ended before anything was written.
    fn dispatch(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        body: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> BoxFuture<'_, Dispatched>;

    /// Whether a sent message arrived, by the arrival rule, from what `read` knows of it.
    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        read: SettleRead,
    ) -> BoxFuture<'_, DeliveryObservation>;
}

/// Handing a message over to a session whose plugin asks ReviewQ for it.
pub trait PolledSend: Send + Sync {
    /// Where the session's transcript stands before the message is handed over.
    fn anchor(&self, session: TranscriptSession) -> BoxFuture<'_, Result<TranscriptAnchor>>;

    /// Finds the handed-over message's own row, `input`, in the transcript after `anchor`.
    fn confirm_prompt(
        &self,
        session: TranscriptSession,
        anchor: TranscriptAnchor,
        input: InputId,
        body: MessageBody,
    ) -> BoxFuture<'_, Result<()>>;

    /// What the transcript after `anchor` shows of the handed-over message `body`, read by the
    /// service when the plugin that handed it over cannot say.
    fn find_prompt(
        &self,
        session: TranscriptSession,
        anchor: TranscriptAnchor,
        body: MessageBody,
    ) -> BoxFuture<'_, Result<PromptRecord>>;
}

/// What an agent's transcript shows of a prompt handed over after an anchor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptRecord {
    /// The prompt's own row, which proves it arrived.
    Row(ArrivedInput),
    /// The agent holds it queued, not yet run and not taken back.
    Queued,
    /// The person took it back from the queue.
    Removed,
    /// Nothing shows it.
    Absent,
}

/// What an agent's own rows prove of the process of a session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostProof {
    Gone,
    Running,
    /// Nothing tells, as for a process in another pid namespace of the same boot.
    Unknown,
}

/// Trusting ReviewQ's own hooks in the agent.
pub trait HookTrust: Send + Sync {
    /// Asks the agent to trust ReviewQ's own hooks in its home folder, and only those, and
    /// returns what it says of them. Cheap when nothing that decides trust changed since the
    /// last check. The agent logs a failure.
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval>>;
}

/// Polling one session for questions, permission prompts, failures and subagents.
pub trait AttentionPoll: Send + Sync {
    /// What the agent kept of its earlier polls of `session` in its own rows: the failed turn
    /// it already reported, and where the next read of the session's subagents starts. Read
    /// inside core's read of the page of tracked sessions; it makes no network or provider
    /// call.
    fn last_poll(
        &self,
        db: &Connection,
        session: &SessionKey,
    ) -> Result<(Option<TurnId>, Option<ChildCursor>)>;

    fn observe_attention(
        &self,
        tracked: TrackedSession,
    ) -> BoxFuture<'_, Result<Option<Attention>>>;
}

/// Resuming a session after a usage or capacity limit.
pub trait LostSessionRecovery: Send + Sync {
    fn prepare_recovery(
        &self,
        candidate: &Candidate,
    ) -> BoxFuture<'_, Result<(RecoveryAuthorization, ReadyWorkflow)>>;
}

/// The proof a request of the agent's plugin carries for one session.
pub trait RequestProof: Send + Sync {
    /// Admits a request carrying `headers` for `session` when it comes from the plugin that
    /// session's proof belongs to, or when the session has none to check; `Unauthorized`
    /// otherwise.
    fn check<'a>(
        &'a self,
        session: &'a SessionKey,
        headers: &'a HeaderMap,
    ) -> BoxFuture<'a, Result<()>>;
}

/// The end of presences an agent's plugin reported whose process died.
pub trait HostExpiry: Send + Sync {
    /// Ends, through `presence`, each of `not_gone` whose trusted process is proven dead, as the
    /// agent's own rows in `store` name it. Core ended the presences gone by silence first.
    fn end_dead_hosts<'a>(
        &'a self,
        not_gone: Vec<PresenceGeneration>,
        store: &'a AgentStore,
        presence: &'a dyn Presence,
    ) -> BoxFuture<'a, Result<()>>;

    /// What the agent's own rows in `store` prove of the process of each of `sessions`, in
    /// their order.
    fn hosts<'a>(
        &'a self,
        sessions: Vec<SessionKey>,
        store: &'a AgentStore,
    ) -> BoxFuture<'a, Result<Vec<HostProof>>>;
}

/// What the agent proves of one session: who it is, where its transcript is, and what it is
/// doing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionProof {
    pub binding: AgentBinding,
    pub source: Option<AbsolutePath>,
    pub activity: Option<SessionActivity>,
    pub metadata: SessionMetadata,
}

/// A tool call the agent shows still running in the lead's session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveCall {
    pub lead: LeadTarget,
    pub turn_id: TurnId,
    pub call_id: String,
    pub source_generation: String,
    pub source_position: u64,
    pub request_entry_id: Option<InputId>,
}

/// Who a tool call says made it, before anything is looked up. Only the agent reads it.
#[derive(Debug)]
pub enum CallerClaim {
    /// The MCP request's `_meta`.
    Mcp(Map<String, Value>),
    /// The caller the agent's plugin proves on a tool route.
    Bound(CallerBinding),
}

/// A tool call's caller as the agent read it from the claim.
#[derive(Clone)]
pub struct CallerLookup {
    /// The agent's ID for the call, recorded with every reviewing call.
    pub call_id: String,
    /// The turn the call belongs to, when the agent names it.
    pub turn: Option<TurnId>,
    /// Ties the caller to its run's lead inside the read or write the call guards: the lead,
    /// and the calling subagent when not the lead. `Forbidden` when it ties to none. It reads
    /// only through core's public reads and makes no network or provider call.
    pub find: CallerFind,
}

/// An agent's step inside one of core's writes: it writes only the agent's own rows and makes
/// no network or provider call.
pub type AgentStep<T> = Box<dyn FnOnce(&Connection) -> Result<T> + Send>;

/// The agent's step that finds a caller's lead and subagent.
pub type CallerFind =
    Arc<dyn Fn(&Connection) -> Result<(LeadTarget, Option<AgentSessionId>)> + Send + Sync>;

/// The caller core found for a tool call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolCaller {
    /// The run's registered lead.
    pub lead: LeadTarget,
    /// The calling subagent, by its own session ID; `None` for the lead itself.
    pub child: Option<AgentSessionId>,
    pub call_id: String,
    pub turn: Option<TurnId>,
}

impl ToolCaller {
    /// Runs `lookup`'s step on `db`.
    pub fn find(db: &Connection, lookup: &CallerLookup) -> Result<Self> {
        let (lead, child) = (lookup.find)(db)?;
        Ok(Self {
            lead,
            child,
            call_id: lookup.call_id.clone(),
            turn: lookup.turn.clone(),
        })
    }

    /// `Lead` only for the lead itself; every subagent is a child.
    pub fn role(&self) -> CallerRole {
        if self.child.is_some() {
            CallerRole::Child
        } else {
            CallerRole::Lead
        }
    }

    pub fn provider(&self) -> &ProviderId {
        self.lead.binding().identity().provider()
    }

    /// The session the call came from: the subagent's own, or the lead's.
    pub fn agent_session(&self) -> &AgentSessionId {
        self.child
            .as_ref()
            .unwrap_or_else(|| self.lead.binding().identity().agent_session_id())
    }
}

/// A model the launch form offers, with its efforts.
pub struct Model {
    pub id: String,
    pub label: String,
    pub is_default: bool,
    pub default_effort: Option<String>,
    pub efforts: Vec<String>,
}

/// A skill an agent offers in a checkout, with its description when it is fit to show.
pub struct SkillOption {
    pub skill: Skill,
    pub description: Option<String>,
}

impl SkillOption {
    /// Keeps `description` only when it is not blank, at most 2 KiB, and free of control
    /// characters other than line breaks and tabs.
    pub fn new(skill: Skill, description: Option<String>) -> Self {
        Self {
            skill,
            description: description.filter(|text| {
                !text.trim().is_empty()
                    && text.len() <= 2048
                    && !text.chars().any(|character| {
                        character.is_control() && !matches!(character, '\n' | '\r' | '\t')
                    })
            }),
        }
    }
}

/// One session an attention poll reads.
pub struct TrackedSession {
    pub session: TranscriptSession,
    /// What the agent's `last_poll` read for the session.
    pub known_failure: Option<TurnId>,
    pub child_cursor: Option<ChildCursor>,
    pub started_at_ms: i64,
    pub questions: Vec<ObservedAgentQuestion>,
    /// The session is its run's lead, and the run has an open pass that is not waiting, or
    /// unpublished records on a published version and no pass: whether the lead is idle can
    /// change what settling does. Only then does an agent read the saved turns of a thread
    /// its connection has not loaded to tell whether it is idle; otherwise such a thread is
    /// unknown.
    pub idle_decides: bool,
}

/// Where the next read of a session's subagents starts.
pub struct ChildCursor {
    pub cursor: String,
    pub archived: bool,
}

/// A subagent one poll found, proven.
pub struct DiscoveredChild {
    /// ReviewQ's key for the subagent's session, in the agent's own form.
    pub session_key: String,
    pub proof: SessionProof,
}

/// What one attention poll found in a session.
pub struct Attention {
    pub activity: Option<SessionActivity>,
    pub metadata: SessionMetadata,
    /// The subagents the poll read, when it read them.
    pub children: Option<Vec<DiscoveredChild>>,
    /// Writes the agent's own record of the poll, such as the failed turn it reported and
    /// where its next read of subagents starts, in the same write that records the
    /// notifications.
    pub record: AgentStep<()>,
    pub recoverable: Option<AgentFailure>,
    pub events: Vec<Occurrence>,
    pub async_questions: Vec<ObservedAgentQuestion>,
}

/// What asking an agent to trust ReviewQ's own hooks found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookApproval {
    /// The agent now trusts this many hooks it did not trust before.
    Approved(usize),
    /// The agent already trusted every hook of ReviewQ's it lists.
    AlreadyTrusted,
    /// The agent lists no hook of ReviewQ's.
    NotListed,
    /// This version of the agent cannot say or record which hooks it trusts.
    Unsupported,
}

/// Where a session's transcript file stood before a polled message was handed over, so that
/// the message can be found after it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptAnchor {
    pub source_generation: String,
    pub file: FilePosition,
}
