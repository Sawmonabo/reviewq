//! Claude Code as core asks for an agent, what it proves of its sessions and who made its tool
//! calls: the plugin proves the linked session and names the calling subagent, and the session
//! ties the call to the Claude run it leads.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::{
    ActiveCall, AgentInterrupts, AgentLauncher, AgentProvider, AgentQuestions, AgentSessions,
    CallerClaim, CallerLookup, HostExpiry, PolledSend, RequestProof, SessionProof,
    TranscriptAnchor,
};
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::providers::agents::services::AgentStore;
use reviewq_core::sessions::identity::{HostProvider, LeadTarget};
use reviewq_core::sessions::readiness::{Readiness, ReadinessCheck};
use reviewq_core::sessions::{
    ClaudeContext, HostActivity, MessageBody, ProvenSubagent, SessionMetadata, run_lead,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::TerminalHandoff;
use reviewq_protocol::ids::{AgentSessionId, InputId, SessionKey, TurnId};
use reviewq_utils::fs::AbsolutePath;
use rusqlite::Connection;

use super::cli::Cli;
use super::descriptor::DESCRIPTOR;
use super::plugin_sessions::{ClaudeExpiry, PluginProof};
use super::routes::{RouteServices, routes};
use super::transcript::locate::{claude_lead_source, inspect_claude_lead, verified_claude_child};
use super::transcript::prompt::{claude_anchor, claude_confirm_prompt};
use super::{Claude, jobs, readiness, validate_id};
use crate::providers::absent::{AbsentAgent, AbsentPart};

/// Claude Code when this installation lacks its home folder. It fills the parts Claude Code
/// fills below, so the registry still reads it as polling and not resuming a lost session.
/// `absent` gives it Claude Code's routes and its check of the plugin's proof.
pub const ABSENT: AbsentAgent = AbsentAgent {
    descriptor: &DESCRIPTOR,
    sessions: &ClaudeSessions,
    direct_send: false,
    polled_send: true,
    hook_trust: false,
    attention: false,
    recovery: false,
    live_transcript: false,
    request_proof: None,
    routes: Vec::new(),
};

/// Claude Code as one agent: the transcript side answers the questions and hands messages
/// over, the presence its plugin reports tells whether a lead is ready, and the program
/// launches, stops and reopens jobs. With a home folder but no program, links and the plugin
/// still work, and the launcher and interrupt answer as an absent agent's. Each part is the
/// object start-up already built and shares with its other holders.
pub struct ClaudeCode {
    claude: Arc<Claude>,
    cli: Option<Arc<Cli>>,
    store: AgentStore,
    proof: PluginProof,
    routes: Vec<Route>,
}

impl ClaudeCode {
    pub fn new(claude: Arc<Claude>, cli: Option<Arc<Cli>>, store: AgentStore) -> Self {
        Self {
            proof: PluginProof::new(store.clone()),
            claude,
            cli,
            store,
            routes: Vec::new(),
        }
    }

    /// Claude Code with its routes over `services`.
    pub fn serving(mut self, services: RouteServices) -> Self {
        self.routes = routes(services, Some(self.claude.clone()));
        self
    }
}

/// Claude Code is built only with its home folder; its program is the `Cli`.
impl AgentProvider for ClaudeCode {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn present(&self) -> bool {
        true
    }

    fn has_program(&self) -> bool {
        self.cli.is_some()
    }

    fn sessions(&self) -> &dyn AgentSessions {
        self
    }

    fn launcher(&self) -> &dyn AgentLauncher {
        match self.cli.as_deref() {
            Some(cli) => cli,
            None => &AbsentPart,
        }
    }

    fn questions(&self) -> &dyn AgentQuestions {
        self.claude.as_ref()
    }

    fn interrupts(&self) -> &dyn AgentInterrupts {
        match self.cli.as_deref() {
            Some(cli) => cli,
            None => &AbsentPart,
        }
    }

    fn polled_send(&self) -> Option<&dyn PolledSend> {
        Some(self.claude.as_ref())
    }

    fn request_proof(&self) -> Option<&dyn RequestProof> {
        Some(&self.proof)
    }

    fn routes(&self) -> Vec<Route> {
        self.routes.clone()
    }
}

/// A tool call is read as `ClaudeSessions` reads it; a session is proven from its transcript
/// in the home folder, without the program; readiness is read from the turn the plugin
/// reports, and the terminal from the program's jobs.
impl AgentSessions for ClaudeCode {
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup, Error> {
        ClaudeSessions.read_caller(claim)
    }

    fn prove(&self, session: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async move {
            validate_id(&session)?;
            let home = self.claude.home.clone();
            self.claude
                .blocking_read(move |stopped| inspect_claude_lead(home, session, stopped))
                .await
        })
    }

    fn readiness<'a>(
        &'a self,
        lead: &'a LeadTarget,
        _: ReadinessCheck,
    ) -> BoxFuture<'a, Result<Readiness, Error>> {
        Box::pin(readiness::readiness(&self.store, lead))
    }

    fn ended_and_idle<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: &'a TurnId,
    ) -> BoxFuture<'a, Result<bool, Error>> {
        Box::pin(readiness::ended_and_idle(&self.store, lead, turn))
    }

    fn verify_active_call<'a>(
        &'a self,
        lead: &'a LeadTarget,
        turn: Option<&'a TurnId>,
        call: &'a str,
    ) -> BoxFuture<'a, Result<ActiveCall, Error>> {
        Box::pin(readiness::active_call(
            &self.claude,
            &self.store,
            lead,
            turn,
            call,
        ))
    }

    fn terminal<'a>(
        &'a self,
        session: &'a TranscriptSession,
        open: bool,
    ) -> BoxFuture<'a, Result<TerminalHandoff, Error>> {
        match self.cli.as_deref() {
            Some(cli) => Box::pin(jobs::terminal(&cli.terminal, session, open)),
            None => Box::pin(async { Ok(TerminalHandoff::ConfigureProvider) }),
        }
    }

    fn host_expiry(&self) -> Option<&dyn HostExpiry> {
        Some(&ClaudeExpiry)
    }
}

/// Claude Code's sessions as its tool calls name them, and the sessions part of a Claude Code
/// this installation lacks. It holds nothing, so tool calls are read whether or not Claude Code
/// is set up here, and it proves no session: Claude Code itself does. Everything else answers
/// as for a Claude Code that is not there.
pub struct ClaudeSessions;

impl AgentSessions for ClaudeSessions {
    /// Reads the binding the plugin posted. Claude Code files only through its plugin, so an
    /// MCP claim names no caller of its and is `Forbidden`.
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup, Error> {
        let CallerClaim::Bound(binding) = claim else {
            return Err(Error::Forbidden);
        };
        let session = binding.session_key;
        let subagent = binding
            .agent_id
            .map(|agent| agent.as_str().parse())
            .transpose()
            .map_err(|_| Error::InvalidRequest)?;
        Ok(CallerLookup {
            call_id: binding.call_id.as_str().to_owned(),
            turn: binding.turn_id,
            find: Arc::new(move |db| find(db, &session, subagent.as_ref())),
        })
    }

    /// Claude Code is not set up here, so no session can be proven.
    fn prove(&self, _: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// Not asked: core holds a lead whose agent is not there before it asks.
    fn readiness<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: ReadinessCheck,
    ) -> BoxFuture<'a, Result<Readiness, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn ended_and_idle<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: &'a TurnId,
    ) -> BoxFuture<'a, Result<bool, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn verify_active_call<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: Option<&'a TurnId>,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ActiveCall, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// Claude Code's program and home folder are to be configured first.
    fn terminal<'a>(
        &'a self,
        _: &'a TranscriptSession,
        _: bool,
    ) -> BoxFuture<'a, Result<TerminalHandoff, Error>> {
        Box::pin(async { Ok(TerminalHandoff::ConfigureProvider) })
    }

    /// Presences stored while Claude Code was set up here still end.
    fn host_expiry(&self) -> Option<&dyn HostExpiry> {
        Some(&ClaudeExpiry)
    }
}

impl PolledSend for Claude {
    fn anchor(&self, session: TranscriptSession) -> BoxFuture<'_, Result<TranscriptAnchor, Error>> {
        Box::pin(self.read_session(session, |session, cancelled| {
            claude_anchor(&session, cancelled)
        }))
    }

    fn confirm_prompt(
        &self,
        session: TranscriptSession,
        anchor: TranscriptAnchor,
        input: InputId,
        body: MessageBody,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(self.read_session(session, move |session, cancelled| {
            claude_confirm_prompt(&session, &anchor, &input, &body, cancelled)
        }))
    }
}

/// A subagent the plugin reported of a lead's session, before it is proven from the lead's
/// transcript.
pub struct ClaudeChild {
    pub generation: String,
    pub sequence: u64,
    pub id: AgentSessionId,
    pub parent: Option<AgentSessionId>,
    pub cwd: AbsolutePath,
    pub activity: HostActivity,
    pub metadata: SessionMetadata,
}

/// What the plugin's routes ask of Claude Code's home folder.
impl Claude {
    /// Whether the plugin's session runs in this installation's Claude Code home folder.
    pub fn accepts_profile(&self, profile: &AbsolutePath) -> bool {
        profile == &self.home
    }

    /// Proves `child`, which the plugin reported, from the transcript of its lead `root`.
    pub async fn prove_child(
        &self,
        root: TranscriptSession,
        child: ClaudeChild,
    ) -> Result<ProvenSubagent, Error> {
        self.read_session(root, move |root, cancelled| {
            let cwd = child
                .cwd
                .as_path()
                .canonicalize()
                .unwrap_or_else(|_| child.cwd.as_path().to_path_buf());
            // The verified child record must still match this exact stored directory.
            let cwd = AbsolutePath::from_canonical(cwd).map_err(|_| Error::Forbidden)?;
            let binding = AgentBinding::new(
                AgentIdentity::new(
                    HostProvider::Claude,
                    root.binding.identity().profile().clone(),
                    child.id,
                ),
                cwd,
            );
            let source = verified_claude_child(&root, &binding, cancelled)?;
            let id = binding.identity().native_id().as_str();
            let session_key = format!("claude:{}:{id}", root.binding.identity().native_id());
            Ok(ProvenSubagent {
                session_key,
                generation: child.generation,
                sequence: child.sequence,
                binding,
                parent: child.parent,
                source,
                activity: child.activity,
                metadata: child.metadata,
            })
        })
        .await
    }

    /// Proves the session a plugin hook names from its transcript in this home folder.
    pub async fn prove(&self, context: ClaudeContext) -> Result<SessionProof, Error> {
        if context.profile != self.home {
            return Err(Error::Forbidden);
        }
        validate_id(&context.session_id)?;
        self.blocking_read(move |stopped| {
            let identity =
                AgentIdentity::new(HostProvider::Claude, context.profile, context.session_id);
            let binding = AgentBinding::new(identity, context.cwd);
            let source = claude_lead_source(&binding, context.transcript.as_ref(), stopped)?
                .ok_or(Error::NotFound)?;
            Ok(SessionProof {
                binding,
                source: Some(source),
                activity: None,
                metadata: Default::default(),
            })
        })
        .await
    }
}

/// Claude Code without its home folder: `ABSENT` with Claude Code's routes over `services`,
/// which answer as without it, and its check of the plugin's proof, which reads only the store.
pub fn absent(services: RouteServices) -> AbsentAgent {
    AbsentAgent {
        request_proof: Some(Box::new(PluginProof::new(AgentStore::new(&services.core)))),
        routes: routes(services, None),
        ..ABSENT
    }
}

/// The Claude run whose registered lead session is `session`, and the calling subagent when
/// the plugin names one; every subagent calls through the lead's session. `Forbidden` when the
/// session leads no Claude run.
fn find(
    db: &Connection,
    session: &SessionKey,
    subagent: Option<&AgentSessionId>,
) -> Result<(LeadTarget, Option<AgentSessionId>), Error> {
    let lead = match run_lead(db, session) {
        Ok(lead) => lead,
        Err(Error::NotFound) => return Err(Error::Forbidden),
        Err(error) => return Err(error),
    };
    if lead.binding().identity().provider() != HostProvider::Claude {
        return Err(Error::Forbidden);
    }
    Ok((lead, subagent.cloned()))
}
