//! Claude Code: what it declares, the `claude` program, its jobs, what it proves of its
//! sessions, the questions it asks, its readiness and its transcript files.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::transcripts::file::Cancel;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::Semaphore;

pub mod cli;
pub mod commands;
pub mod descriptor;
mod installer;
pub mod jobs;
pub mod plugin_sessions;
pub mod provider;
pub mod questions;
mod readiness;
pub mod routes;
pub mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    installer: &installer::INSTALLER,
    // No Claude Code command asks for the session it runs in.
    current_session: None,
};

pub struct Claude {
    home: AbsolutePath,
    reads: Arc<Semaphore>,
    questions: questions::Questions,
}

impl Claude {
    /// Selects one owned Claude Code home without starting a process.
    pub fn new(home: PathBuf) -> Result<Self, Error> {
        let home = home.canonicalize().map_err(|_| Error::Unavailable)?;
        let metadata = home.metadata().map_err(|_| Error::Unavailable)?;
        if !metadata.is_dir()
            || metadata.mode() & 0o022 != 0
            || metadata.uid() != rustix::process::getuid().as_raw()
        {
            return Err(Error::Forbidden);
        }
        Ok(Self {
            home: AbsolutePath::from_canonical(home).map_err(|_| Error::InvalidRequest)?,
            reads: Arc::new(Semaphore::new(4)),
            questions: questions::Questions::default(),
        })
    }

    /// Runs `operation` on `session`'s transcript, refusing a session of another home or with
    /// no transcript.
    async fn read_session<T: Send + 'static>(
        &self,
        session: TranscriptSession,
        operation: impl FnOnce(TranscriptSession, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if session.binding.identity().profile() != &self.home || session.source.is_none() {
            return Err(Error::Forbidden);
        }
        self.blocking_read(move |stopped| operation(session, stopped))
            .await
    }

    /// Runs `operation` on a blocking thread once one of the read places is free. Dropping
    /// the wait stops the read.
    async fn blocking_read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let permit = reviewq_utils::wait::owned_until(
            self.reads.clone(),
            tokio::time::Instant::now() + LONG,
        )
        .await?;
        let cancel = Cancel::new();
        let stopped = cancel.flag();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation(&stopped)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

fn validate_id(session: &AgentSessionId) -> Result<(), Error> {
    let id = session.as_str();
    if uuid::Uuid::parse_str(id)
        .is_ok_and(|parsed| !parsed.is_nil() && parsed.hyphenated().to_string() == id)
    {
        Ok(())
    } else {
        Err(Error::InvalidRequest)
    }
}
