use std::path::PathBuf;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::SessionProof;
use reviewq_core::sessions::{FollowupResume, SessionActivity, SessionMetadata, SessionState};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use super::Codex;
use super::recovery::CodexErrorInfo;

use crate::providers::codex::descriptor::DESCRIPTOR;

#[derive(Deserialize)]
pub(super) struct ThreadRead {
    pub(crate) thread: Thread,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Thread {
    pub(crate) id: String,
    pub(crate) cwd: PathBuf,
    pub(super) parent_thread_id: Option<String>,
    source: Option<serde_json::Value>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) status: ThreadState,
    pub(crate) model: Option<String>,
    pub(crate) model_provider: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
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
pub(super) enum ThreadState {
    Idle,
    NotLoaded,
    SystemError,
    Active { active_flags: Vec<String> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Turns {
    pub(crate) data: Vec<Turn>,
    pub(super) next_cursor: Option<String>,
    pub(super) backwards_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Turn {
    pub(crate) id: String,
    pub(crate) root_turn_id: Option<String>,
    pub(crate) status: TurnState,
    pub(super) completed_at: Option<i64>,
    pub(super) error: Option<TurnError>,
    pub(crate) items: Vec<Item>,
}

/// Where a turn is, read once from the turn's `status`. A status ReviewQ does not know keeps
/// its text, so what is built from the text reads as before, and it matches no other state.
#[derive(Deserialize, PartialEq)]
#[serde(from = "String")]
pub(super) enum TurnState {
    InProgress,
    Completed,
    Interrupted,
    Failed,
    Unknown(String),
}

impl TurnState {
    /// The status as Codex wrote it.
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::InProgress => "inProgress",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Unknown(status) => status,
        }
    }
}

impl From<String> for TurnState {
    fn from(status: String) -> Self {
        match status.as_str() {
            "inProgress" => Self::InProgress,
            "completed" => Self::Completed,
            "interrupted" => Self::Interrupted,
            "failed" => Self::Failed,
            _ => Self::Unknown(status),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnError {
    pub(super) codex_error_info: Option<CodexErrorInfo>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Item {
    UserMessage {
        id: String,
        client_id: Option<String>,
        content: Vec<Content>,
    },
    AgentMessage {
        id: String,
        text: String,
        questions: Option<Vec<serde_json::Value>>,
    },
    CommandExecution {
        id: String,
        command: String,
        source: Option<String>,
        status: String,
        aggregated_output: Option<String>,
    },
    Plan {
        id: String,
        text: String,
    },
    McpToolCall {
        id: String,
        server: String,
        tool: String,
        status: String,
        arguments: Option<serde_json::Value>,
        result: Option<serde_json::Value>,
    },
    CollabAgentToolCall {
        id: String,
        tool: String,
        status: String,
        sender_thread_id: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum Content {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

impl Codex {
    /// Proves that `native_id` is a lead thread of this Codex: `Conflict` for a subagent's.
    pub(super) async fn prove_lead(
        &self,
        native_id: AgentSessionId,
    ) -> Result<SessionProof, Error> {
        validate_native_id(&native_id)?;
        let thread = self.read_thread(&native_id).await?;
        if !thread.is_lead() {
            return Err(Error::Conflict);
        }
        self.proof(thread, native_id).await
    }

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
            AgentIdentity::new(DESCRIPTOR.provider_id()?, self.profile.clone(), native_id),
            cwd,
        );
        let source = match thread.path {
            Some(path) => {
                crate::providers::codex::transcript::verified_codex_source(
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
        if expected.agent_home() != &self.profile || !DESCRIPTOR.owns(expected.provider()) {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(expected.agent_session_id()).await?;
        if canonical_cwd(thread.cwd.clone()).await? != *lead.binding().cwd() {
            return Err(Error::Conflict);
        }
        Ok(thread)
    }

    pub(super) async fn retained_thread(&self, lead: &LeadTarget) -> Result<Thread, Error> {
        let expected = lead.binding().identity();
        if expected.agent_home() != &self.profile || !DESCRIPTOR.owns(expected.provider()) {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(expected.agent_session_id()).await?;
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
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.profile {
            return Err(Error::NotFound);
        }
        let thread = self.read_thread(identity.agent_session_id()).await?;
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

impl ThreadState {
    fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::NotLoaded => "not_loaded",
            Self::SystemError => "system_error",
            Self::Active { active_flags } if active_flags.is_empty() => "running",
            Self::Active { .. } => "waiting",
        }
    }

    pub(super) fn activity(&self) -> Option<SessionActivity> {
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
        Some(SessionActivity {
            phase,
            has_questions,
        })
    }
}
