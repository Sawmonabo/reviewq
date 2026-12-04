//! Claude Code: what it declares, the `claude` program, its jobs, what it proves of its
//! sessions, the questions it asks, its readiness and its transcript files.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::AgentProvider;
use reviewq_core::providers::agents::registry::{AgentRegistration, BuildFailure};
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::providers::agents::services::{AgentServices, AgentStore};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::transcripts::file::Cancel;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::Semaphore;

pub(crate) mod cli;
pub(crate) mod commands;
pub(crate) mod descriptor;
mod installer;
mod interrupt;
pub(crate) mod jobs;
pub(crate) mod plugin_sessions;
pub(crate) mod provider;
pub(crate) mod questions;
mod readiness;
pub(crate) mod routes;
mod tool_modules;
pub(crate) mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    installer: &installer::INSTALLER,
    hidden_commands: &[commands::HOOK, commands::bridge::BRIDGE, commands::REGISTER],
    commands: &[],
    schema_steps: &[include_str!("claude/schema.sql")],
    // No Claude Code command asks for the session it runs in.
    current_session: None,
    present: |runtime| runtime.home.is_some(),
    build: Claude::build,
};

/// Claude Code with its home folder, and its program when this installation has it.
pub(crate) struct Claude {
    home: AbsolutePath,
    reads: Arc<Semaphore>,
    questions: questions::Questions,
    cli: Option<cli::Cli>,
    store: AgentStore,
    proof: plugin_sessions::PluginProof,
    routes: Vec<Route>,
    stops: interrupt::HeldStops,
}

impl Claude {
    /// Selects one owned Claude Code home without starting a process; its rows are in
    /// `store`.
    pub(crate) fn new(home: PathBuf, store: AgentStore) -> Result<Self, Error> {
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
            cli: None,
            proof: plugin_sessions::PluginProof::new(store.clone()),
            store,
            routes: Vec::new(),
            stops: interrupt::HeldStops::default(),
        })
    }

    /// Claude Code with `cli`, its program.
    pub(crate) fn with_cli(mut self, cli: Option<cli::Cli>) -> Self {
        self.cli = cli;
        self
    }

    /// Claude Code as the service runs it: with its home folder, and its program when it has
    /// one; else absent. The home folder must be the service user's own and not writable by
    /// others.
    fn build(services: AgentServices) -> Result<Arc<dyn AgentProvider>, BuildFailure> {
        let AgentServices {
            core,
            tools,
            store,
            runtime,
        } = services;
        let route_services = routes::RouteServices {
            core,
            tools,
            store: store.clone(),
            shutdown: runtime.shutdown,
        };
        let Some(home) = runtime.home else {
            return Ok(Arc::new(provider::absent(route_services)));
        };
        let home_is_explicit = std::env::var_os(descriptor::DESCRIPTOR.home.variable).is_some();
        let claude = Self::new(home.clone(), store)?;
        let cli = runtime
            .command
            .map(|executable| {
                cli::Cli::new(executable, home, home_is_explicit)
                    .map(|cli| cli.with_wsl_distribution(runtime.wsl_distribution))
            })
            .transpose()?;
        Ok(Arc::new_cyclic(|weak| Self {
            routes: routes::routes(route_services, weak.clone()),
            ..claude.with_cli(cli)
        }))
    }

    /// Runs `operation` on `session`'s transcript, refusing a session of another home or with
    /// no transcript.
    async fn read_session<T: Send + 'static>(
        &self,
        session: TranscriptSession,
        operation: impl FnOnce(TranscriptSession, &AtomicBool) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if session.binding.identity().agent_home() != &self.home || session.source.is_none() {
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
