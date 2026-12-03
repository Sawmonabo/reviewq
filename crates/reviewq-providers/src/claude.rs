//! Companion proof against the selected local Claude Code profile.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures_util::future::BoxFuture;
use reviewq_agents::providers::claude::transcript::locate::{
    claude_lead_source, inspect_claude_lead, verified_claude_child,
};
use reviewq_agents::providers::claude::transcript::prompt::{claude_anchor, claude_confirm_prompt};
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::{PolledSend, SessionProof, TranscriptAnchor};
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::sessions::{
    ClaudeChild, ClaudeCompanion, ClaudeContext, ClaudeQuestionAnswers, HeldQuestion, MessageBody,
    ProvenSubagent,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::{AgentSessionId, InputId, ReportHash};
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::Semaphore;

use reviewq_core::transcripts::file::Cancel;

mod caller;
mod cli;
pub(crate) mod jobs;
mod questions;
mod workflow;
pub use caller::ClaudeSessions;
pub use cli::ClaudeCli;
pub use workflow::ClaudeWorkflow;

pub struct Claude {
    profile: AbsolutePath,
    reads: Arc<Semaphore>,
    questions: questions::Questions,
}

impl Claude {
    /// Selects one owned Claude config root without starting a native process.
    pub fn new(profile: PathBuf) -> Result<Self, Error> {
        let profile = profile.canonicalize().map_err(|_| Error::Unavailable)?;
        let metadata = profile.metadata().map_err(|_| Error::Unavailable)?;
        if !metadata.is_dir()
            || metadata.mode() & 0o022 != 0
            || metadata.uid() != rustix::process::getuid().as_raw()
        {
            return Err(Error::Forbidden);
        }
        Ok(Self {
            profile: AbsolutePath::from_canonical(profile).map_err(|_| Error::InvalidRequest)?,
            reads: Arc::new(Semaphore::new(4)),
            questions: questions::Questions::default(),
        })
    }
}

impl Claude {
    fn read_native<T: Send + 'static>(
        &self,
        session: TranscriptSession,
        operation: impl FnOnce(TranscriptSession, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> BoxFuture<'_, Result<T, Error>> {
        Box::pin(async move {
            if session.binding.identity().profile() != &self.profile || session.source.is_none() {
                return Err(Error::Forbidden);
            }
            let permit = reviewq_utils::wait::owned_until(
                self.reads.clone(),
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            let cancel = Cancel::new();
            let stopped = cancel.flag();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                operation(session, &stopped)
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }
}

impl PolledSend for Claude {
    fn anchor(&self, session: TranscriptSession) -> BoxFuture<'_, Result<TranscriptAnchor, Error>> {
        self.read_native(session, |session, cancelled| {
            claude_anchor(&session, cancelled)
        })
    }

    fn confirm_prompt(
        &self,
        session: TranscriptSession,
        anchor: TranscriptAnchor,
        input: InputId,
        body: MessageBody,
    ) -> BoxFuture<'_, Result<(), Error>> {
        self.read_native(session, move |session, cancelled| {
            claude_confirm_prompt(&session, &anchor, &input, &body, cancelled)
        })
    }
}

impl ClaudeCompanion for Claude {
    fn accepts_profile(&self, profile: &AbsolutePath) -> bool {
        profile == &self.profile
    }
    fn inspect_lead(&self, session: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async move {
            validate_id(&session)?;
            let permit = reviewq_utils::wait::owned_until(
                self.reads.clone(),
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            let profile = self.profile.clone();
            let cancel = Cancel::new();
            let stopped = cancel.flag();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                inspect_claude_lead(profile, session, &stopped)
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }

    fn prove_child(
        &self,
        root: TranscriptSession,
        child: ClaudeChild,
    ) -> BoxFuture<'_, Result<ProvenSubagent, Error>> {
        self.read_native(root, move |root, cancelled| {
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
            Ok(ProvenSubagent {
                generation: child.generation,
                sequence: child.sequence,
                binding,
                parent: child.parent,
                source,
                activity: child.activity,
                metadata: child.metadata,
            })
        })
    }

    fn open_question(
        &self,
        session: TranscriptSession,
        address: HeldQuestion,
        input: &[u8],
    ) -> Result<tokio::sync::oneshot::Receiver<ClaudeQuestionAnswers>, Error> {
        self.watch_question(session, address, input)
    }

    fn finish_question(
        &self,
        session: &TranscriptSession,
        address: &HeldQuestion,
        status: QuestionState,
        answer_digest: Option<ReportHash>,
    ) -> bool {
        self.settle_question(session, address, status, answer_digest)
    }

    fn prove(&self, context: ClaudeContext) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async move {
            if context.profile != self.profile {
                return Err(Error::Forbidden);
            }
            validate_id(&context.session_id)?;
            let permit = reviewq_utils::wait::owned_until(
                self.reads.clone(),
                tokio::time::Instant::now() + LONG,
            )
            .await?;
            let cancel = Cancel::new();
            let stopped = cancel.flag();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let identity =
                    AgentIdentity::new(HostProvider::Claude, context.profile, context.session_id);
                let binding = AgentBinding::new(identity, context.cwd);
                let source = claude_lead_source(&binding, context.transcript.as_ref(), &stopped)?
                    .ok_or(Error::NotFound)?;
                Ok(SessionProof {
                    binding,
                    source: Some(source),
                    activity: None,
                    metadata: Default::default(),
                })
            })
            .await
            .map_err(|_| Error::Unavailable)?
        })
    }
}

fn validate_id(session: &AgentSessionId) -> Result<(), Error> {
    let native = session.as_str();
    if uuid::Uuid::parse_str(native)
        .is_ok_and(|id| !id.is_nil() && id.hyphenated().to_string() == native)
    {
        Ok(())
    } else {
        Err(Error::InvalidRequest)
    }
}
