//! Codex: what it declares, its commands and routes, the questions it asks, its transcript
//! files, and the connection to the user's Codex that every live call goes through.

use std::borrow::Cow;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;

use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_core::providers::agents::provider::AgentProvider;
use reviewq_core::providers::agents::registry::{AgentRegistration, BuildFailure};
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::providers::agents::services::{AgentRuntime, AgentServices, AgentStore};
use reviewq_core::sessions::terminal::TerminalProgram;
use reviewq_core::{Error, WeakCore};
use reviewq_utils::fs::AbsolutePath;

use self::descriptor::DESCRIPTOR;
pub(crate) use self::hooks::trust::{HookRevocation, approve_hooks, revoke_hooks};

mod attention;
mod caller;
mod catalog;
mod children;
pub(crate) mod commands;
mod connection;
mod delivery;
pub(crate) mod descriptor;
mod hooks;
pub(crate) mod installer;
mod interrupt;
mod launch;
mod live_transcript;
mod polls;
pub(crate) mod provider;
pub(crate) mod questions;
mod readiness;
mod recovery;
pub(crate) mod routes;
mod session;
pub(crate) mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    installer: &installer::INSTALLER,
    hidden_commands: &[commands::HOOK],
    commands: &[commands::LINK],
    schema_steps: &[include_str!("codex/schema.sql")],
    current_session: Some(commands::current_session),
    present: |runtime| program_and_home(runtime).is_some(),
    build: Codex::build,
};

/// The name of ReviewQ's MCP server in Codex: its key in the `.mcp.json` of the Codex plugin
/// ReviewQ installs, and the name Codex reports its startup under.
pub(crate) const MCP_SERVER: &str = "reviewq";

/// Codex answered with an error or a reply ReviewQ cannot read, so asking again gets the same
/// answer.
const UNUSABLE: Error = Error::Provider(ProviderProblem {
    provider: reviewq_protocol::ids::ProviderId::from_static(DESCRIPTOR.id),
    kind: ProblemKind::Unusable,
    message: Cow::Borrowed(DESCRIPTOR.texts.unusable),
    retry_after: None,
});

pub(crate) struct Codex {
    executable: PathBuf,
    home: AbsolutePath,
    hook_command: Option<String>,
    trust_record: Option<hooks::trust::TrustRecord>,
    last_hook_check: hooks::trust::LastCheck,
    connection: connection::Connection,
    question_proofs: tokio::sync::Semaphore,
    capacity: tokio::sync::Mutex<Option<(std::time::Instant, recovery::Usage)>>,
    turn_settings: Option<(String, String)>,
    turn_lookups: live_transcript::turn_lookup::TurnLookups,
    /// The daemon process that took each open stop's last `turn/interrupt`.
    stops: interrupt::StopServers,
    document: std::sync::Arc<tokio::sync::Mutex<Option<live_transcript::reads::PreparedDocument>>>,
    restore_grace: std::time::Duration,
    /// The program and home folder as configured, which reopen a thread in a terminal.
    terminal: TerminalProgram,
    /// The routes its hooks, `reviewq link`, `reviewq action` and the installer call.
    routes: Vec<Route>,
}

impl Codex {
    /// Selects one provider executable and home without starting a host or a turn.
    pub(crate) fn new(
        executable: PathBuf,
        home: PathBuf,
        turn_settings: Option<(String, String)>,
    ) -> Result<Self, Error> {
        let terminal = TerminalProgram {
            executable: executable.clone(),
            home: home.clone(),
            home_is_explicit: true,
            wsl_distribution: None,
        };
        let executable = executable.canonicalize().map_err(|_| Error::Unavailable)?;
        if !executable.is_file() {
            return Err(Error::InvalidRequest);
        }
        let home = home.canonicalize().map_err(|_| Error::Unavailable)?;
        let owner = connection::home_owner(&home)?;
        if turn_settings.as_ref().is_some_and(|(model, effort)| {
            model.is_empty()
                || model.len() > 256
                || model.chars().any(char::is_control)
                || !matches!(
                    effort.as_str(),
                    "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
                )
        }) {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            connection: connection::Connection::new(executable.clone(), home.clone(), owner),
            executable,
            hook_command: None,
            trust_record: None,
            last_hook_check: Default::default(),
            question_proofs: tokio::sync::Semaphore::new(4),
            capacity: tokio::sync::Mutex::new(None),
            home: AbsolutePath::from_canonical(home).map_err(|_| Error::InvalidRequest)?,
            turn_settings,
            turn_lookups: live_transcript::turn_lookup::TurnLookups::default(),
            stops: interrupt::StopServers::default(),
            document: Default::default(),
            restore_grace: attention::RESTORE_GRACE,
            terminal,
            routes: Vec::new(),
        })
    }

    /// Names the WSL distribution a Windows terminal opens a thread in.
    pub(crate) fn with_wsl_distribution(mut self, distribution: Option<String>) -> Self {
        self.terminal.wsl_distribution = distribution;
        self
    }

    /// Names the command of ReviewQ's own hooks in this home, which `approve_hooks` may
    /// trust. Only the installed service knows it.
    pub(crate) fn with_hook_command(mut self, command: Option<String>) -> Self {
        self.hook_command = command;
        self
    }

    /// Names where ReviewQ keeps when it last wrote Codex's trust in its hooks: `read` gives
    /// that time, and `note` records a new write made no earlier than the time it is given.
    /// Only the installed service has the record, whose owner keeps its format.
    pub(crate) fn with_trust_record<R, N>(mut self, record: Option<(R, N)>) -> Self
    where
        R: Fn() -> Option<std::time::SystemTime> + Send + Sync + 'static,
        N: Fn(std::time::SystemTime) + Send + Sync + 'static,
    {
        self.trust_record = record.map(|(read, note)| hooks::trust::TrustRecord {
            read: Box::new(read),
            note: Box::new(note),
        });
        self
    }

    /// Codex, serving its routes over `core` and `store`.
    pub(crate) fn serving(self, core: WeakCore, store: AgentStore) -> Arc<Self> {
        // An answer whose carrier ended gets one read of its rollout from the settling task.
        let (settling, home) = (core.clone(), self.home.clone());
        self.connection
            .on_carrier_end(Box::new(move |thread, request| {
                if let (Ok(core), Ok(provider), Ok(thread)) =
                    (settling.upgrade(), DESCRIPTOR.provider_id(), thread.parse())
                {
                    core.settle_answers_later(provider, home.clone(), thread, request.to_owned());
                }
            }));
        Arc::new_cyclic(|codex| Self {
            routes: routes::routes(core, store, codex.clone()),
            ..self
        })
    }

    /// Codex as the service runs it: with its program and home folder, else absent. The home
    /// folder must belong to the service user. Only the installed service knows ReviewQ's own
    /// hook command and where it keeps when it last trusted them.
    fn build(services: AgentServices) -> Result<Arc<dyn AgentProvider>, BuildFailure> {
        let AgentServices {
            core,
            store,
            runtime,
            ..
        } = services;
        let Some((executable, home)) = program_and_home(&runtime) else {
            return Ok(Arc::new(provider::absent(core, store)));
        };
        let metadata = home.canonicalize()?.metadata()?;
        if metadata.uid() != rustix::process::getuid().as_raw() {
            return Err("The selected Codex home must belong to the service user.".into());
        }
        let installed = runtime.installed.as_ref();
        Ok(Codex::new(executable.clone(), home.clone(), None)?
            .with_hook_command(installed.and_then(installer::hook_command))
            .with_trust_record(installed.map(installer::trust_record))
            .with_wsl_distribution(runtime.wsl_distribution.clone())
            .serving(core, store))
    }
}

/// Codex's program and home folder, which it is built only with.
fn program_and_home(runtime: &AgentRuntime) -> Option<(&PathBuf, &PathBuf)> {
    runtime.command.as_ref().zip(runtime.home.as_ref())
}
