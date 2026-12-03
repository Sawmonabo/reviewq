use std::path::PathBuf;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::{
    AgentInterrupts, DirectSend, HookApproval, HookTrust, SessionProof,
};
use reviewq_core::providers::agents::transcript::LiveTranscript;
use reviewq_core::sessions::identity::{HostProvider, LeadTarget};
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};
use reviewq_core::sessions::{
    DeliveryObservation, DispatchGuard, FollowupResume, HostActivity, LiveHooks, MessageBody,
    NativeHost, ReportRef, SessionMetadata, SessionState,
};
use reviewq_core::transcripts::{Position, TranscriptSession, VisiblePage};
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, InputId, TurnId};
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use super::Codex;

#[derive(Deserialize)]
pub(super) struct ThreadRead {
    pub thread: Thread,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Thread {
    pub id: String,
    pub cwd: PathBuf,
    pub(super) parent_thread_id: Option<String>,
    source: Option<serde_json::Value>,
    pub path: Option<PathBuf>,
    pub status: ThreadStatus,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub reasoning_effort: Option<String>,
    name: Option<String>,
    agent_nickname: Option<String>,
    agent_role: Option<String>,
    created_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum ThreadStatus {
    Idle,
    NotLoaded,
    SystemError,
    Active { active_flags: Vec<String> },
}

impl LiveTranscript for Codex {
    fn page(
        &self,
        session: TranscriptSession,
        position: Position,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(self.read_history(session, position, limit))
    }

    fn content(
        &self,
        session: TranscriptSession,
        reference: reviewq_core::transcripts::LiveContentRef,
        offset: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Content, Error>> {
        Box::pin(self.read_item_content(session, reference, offset, limit))
    }

    fn document(
        &self,
        session: TranscriptSession,
        reference: reviewq_core::transcripts::LiveContentRef,
        query: reviewq_core::transcripts::document::Query,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::document::Window, Error>> {
        Box::pin(self.read_item_document(session, reference, query))
    }

    fn stamp(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::LiveStamp, Error>> {
        Box::pin(self.read_history_stamp(session, false))
    }

    fn search_stamp(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::LiveStamp, Error>> {
        Box::pin(self.read_history_stamp(session, true))
    }

    fn search(
        &self,
        session: TranscriptSession,
        query: reviewq_core::transcripts::search::LiveSearchQuery,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::search::LiveSearchPage, Error>> {
        Box::pin(self.search_rpc_history(session, query))
    }

    fn signals(
        &self,
        session: TranscriptSession,
        file: Option<(AbsolutePath, reviewq_core::transcripts::SourceAnchor)>,
        generation: String,
    ) -> BoxFuture<
        '_,
        Result<
            Option<tokio::sync::broadcast::Receiver<reviewq_core::transcripts::LiveSignal>>,
            Error,
        >,
    > {
        Box::pin(self.open_history_signals(session, file, generation))
    }

    fn plan(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Plan, Error>> {
        Box::pin(self.read_current_plan(session))
    }

    fn navigation(
        &self,
        session: TranscriptSession,
        query: reviewq_core::transcripts::NavigationQuery,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Navigation, Error>> {
        Box::pin(self.read_prompt_navigation(session, query))
    }

    fn around(
        &self,
        session: TranscriptSession,
        item: InputId,
        anchor: Option<(Position, String)>,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(self.read_around_item(session, item, anchor, limit))
    }
}

impl NativeHost for Codex {
    fn prove(&self, native_id: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async move {
            validate_native_id(&native_id)?;
            let thread = self.read_thread(&native_id).await?;
            if !thread.is_lead() {
                return Err(Error::Conflict);
            }
            self.proof(thread, native_id).await
        })
    }

    fn interruptible_turn(
        &self,
        target: LeadTarget,
    ) -> BoxFuture<'_, Result<Option<TurnId>, Error>> {
        Box::pin(async move { self.active_managed_turn(&target).await })
    }

    fn hooks_live(&self, thread: AgentSessionId) -> BoxFuture<'_, Result<LiveHooks, Error>> {
        Box::pin(async move { Ok(self.own_hooks_live(&thread).await) })
    }
}

impl AgentInterrupts for Codex {
    fn interrupt(&self, guard: InterruptGuard) -> BoxFuture<'_, Result<InterruptState, Error>> {
        let claim = guard.claim();
        Box::pin(self.stop_exact_turn(claim.target.clone(), claim.turn.clone()))
    }

    fn observe_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(self.observe_exact_interrupt(claim.target, claim.turn))
    }
}

impl DirectSend for Codex {
    fn dispatch(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        body: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(self.send_to_thread(target, delivery, body, report, guard))
    }

    fn observe(
        &self,
        target: LeadTarget,
        delivery: DeliveryId,
        cursor: Option<String>,
        require_new_turn: bool,
        latest_only: bool,
    ) -> BoxFuture<'_, DeliveryObservation> {
        Box::pin(self.find_input(target, delivery, cursor, require_new_turn, latest_only))
    }
}

impl HookTrust for Codex {
    fn approve_hooks(&self) -> BoxFuture<'_, Result<HookApproval, Error>> {
        Box::pin(self.approve_own_hooks())
    }
}

impl Codex {
    pub(super) async fn proof(
        &self,
        thread: Thread,
        native_id: AgentSessionId,
    ) -> Result<SessionProof, Error> {
        self.prove_thread(thread, native_id, None).await
    }

    pub(super) async fn prove_thread(
        &self,
        thread: Thread,
        native_id: AgentSessionId,
        parent: Option<reviewq_core::transcripts::TranscriptParent>,
    ) -> Result<SessionProof, Error> {
        validate_native_id(&native_id)?;
        if thread.id != native_id.as_str()
            || thread.parent_thread_id.as_deref()
                != parent.as_ref().map(|owner| owner.session_id.as_str())
        {
            return Err(Error::Conflict);
        }
        let metadata = thread.metadata();
        let cwd = tokio::fs::canonicalize(&thread.cwd)
            .await
            .unwrap_or(thread.cwd);
        let cwd = AbsolutePath::from_canonical(cwd).map_err(|_| Error::Unavailable)?;
        let binding = AgentBinding::new(
            AgentIdentity::new(HostProvider::Codex, self.profile.clone(), native_id),
            cwd,
        );
        let source = match thread.path {
            Some(path) => {
                reviewq_agents::providers::codex::transcript::verified_codex_source(
                    binding.clone(),
                    path,
                    parent,
                )
                .await?
            }
            None => None,
        };
        Ok(SessionProof {
            binding,
            source,
            activity: thread.status.activity(),
            metadata,
        })
    }

    pub(super) async fn verified_thread(&self, lead: &LeadTarget) -> Result<Thread, Error> {
        let expected = lead.binding().identity();
        if expected.profile() != &self.profile || expected.provider() != HostProvider::Codex {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(expected.native_id()).await?;
        if canonical_cwd(thread.cwd.clone()).await? != *lead.binding().cwd() {
            return Err(Error::Conflict);
        }
        Ok(thread)
    }

    pub(super) async fn retained_thread(&self, lead: &LeadTarget) -> Result<Thread, Error> {
        let expected = lead.binding().identity();
        if expected.profile() != &self.profile || expected.provider() != HostProvider::Codex {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(expected.native_id()).await?;
        if !retained_cwd(&thread, lead.binding().cwd()).await? {
            return Err(Error::Conflict);
        }
        Ok(thread)
    }

    pub(super) async fn bound_history_thread(
        &self,
        session: &TranscriptSession,
    ) -> Result<Thread, Error> {
        let identity = session.binding.identity();
        if identity.provider() != HostProvider::Codex || identity.profile() != &self.profile {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(identity.native_id()).await?;
        if thread.parent_thread_id.as_deref()
            != session
                .parent
                .as_ref()
                .map(|parent| parent.session_id.as_str())
            || !retained_cwd(&thread, session.binding.cwd()).await?
        {
            return Err(Error::Conflict);
        }
        Ok(thread)
    }

    pub(super) async fn read_thread(&self, native_id: &AgentSessionId) -> Result<Thread, Error> {
        let found: ThreadRead = self
            .connection
            .read(
                "thread/read",
                json!({"threadId":native_id.as_str(),"includeTurns":false}),
                None,
            )
            .await?;
        if found.thread.id != native_id.as_str() {
            return Err(Error::Conflict);
        }
        Ok(found.thread)
    }

    /// Resumes the saved conversation `thread` of `lead`, as `connection::loads` does, its
    /// tools' start included by `by`.
    pub(super) async fn resume_exact_thread(
        &self,
        lead: &LeadTarget,
        thread: &Thread,
        followup: Option<FollowupResume>,
        by: Instant,
    ) -> Result<Thread, Error> {
        if followup
            .as_ref()
            .is_some_and(|guard| guard.thread().as_str() != thread.id)
        {
            return Err(Error::Conflict);
        }
        let resumed: ThreadRead = self
            .connection
            .resume_thread(&thread.id, followup, by)
            .await?;
        if resumed.thread.id != thread.id
            || canonical_cwd(resumed.thread.cwd.clone()).await? != *lead.binding().cwd()
        {
            return Err(Error::Conflict);
        }
        Ok(resumed.thread)
    }
}

pub(super) async fn retained_cwd(thread: &Thread, expected: &AbsolutePath) -> Result<bool, Error> {
    if thread.cwd == expected.as_path() {
        return Ok(true);
    }
    Ok(canonical_cwd(thread.cwd.clone()).await? == *expected)
}

pub(super) async fn canonical_cwd(path: PathBuf) -> Result<AbsolutePath, Error> {
    let cwd = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| Error::Unavailable)?;
    if !tokio::fs::metadata(&cwd)
        .await
        .map_err(|_| Error::Unavailable)?
        .is_dir()
    {
        return Err(Error::Unavailable);
    }
    AbsolutePath::from_canonical(cwd).map_err(|_| Error::Unavailable)
}

fn validate_native_id(id: &AgentSessionId) -> Result<(), Error> {
    let value = Uuid::parse_str(id.as_str()).map_err(|_| Error::InvalidRequest)?;
    if value.is_nil() || value.hyphenated().to_string() != id.as_str() {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

impl Thread {
    pub(super) fn is_lead(&self) -> bool {
        self.parent_thread_id.is_none()
            && self
                .source
                .as_ref()
                .and_then(|source| source.get("subAgent"))
                .is_none()
    }

    pub(super) fn metadata(&self) -> SessionMetadata {
        use reviewq_core::providers::safe_label;
        SessionMetadata {
            name: [&self.name, &self.agent_nickname, &self.agent_role]
                .into_iter()
                .find_map(|value| safe_label(value.as_deref()?, 512).ok()),
            status: Some(self.status.label().to_owned()),
            started_at_ms: self
                .created_at
                .filter(|time| *time > 0)
                .and_then(|time| time.checked_mul(1000)),
            model: self
                .model
                .as_deref()
                .and_then(|value| safe_label(value, 256).ok()),
            effort: self
                .reasoning_effort
                .as_deref()
                .and_then(|value| safe_label(value, 64).ok()),
        }
    }
}

impl ThreadStatus {
    fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::NotLoaded => "not_loaded",
            Self::SystemError => "system_error",
            Self::Active { active_flags } if active_flags.is_empty() => "running",
            Self::Active { .. } => "waiting",
        }
    }

    pub(super) fn activity(&self) -> Option<HostActivity> {
        let (phase, has_questions) = match self {
            Self::Idle => (SessionState::Idle, false),
            Self::SystemError => (SessionState::Failed, false),
            Self::NotLoaded => return None,
            Self::Active { active_flags } => {
                let phase = if active_flags.is_empty() {
                    SessionState::Working
                } else {
                    SessionState::Blocked
                };
                (
                    phase,
                    active_flags.iter().any(|flag| flag == "waitingOnUserInput"),
                )
            }
        };
        Some(HostActivity {
            phase,
            has_questions,
        })
    }
}
