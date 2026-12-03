//! Codex: what it declares, its commands and routes, the questions it asks, its transcript
//! files, and the connection to the user's Codex that every live call goes through.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_core::providers::agents::registry::AgentRegistration;
use reviewq_core::providers::agents::routes::Route;
use reviewq_core::sessions::terminal::TerminalProgram;
use reviewq_core::{Core, Error, settings};
use reviewq_utils::fs::AbsolutePath;

pub use self::caller::CodexSessions;
use self::descriptor::DESCRIPTOR;
pub use self::hooks::trust::{HookRevocation, approve_hooks, revoke_hooks};

mod attention;
mod caller;
mod catalog;
mod children;
pub mod commands;
mod connection;
mod delivery;
pub mod descriptor;
mod hooks;
pub mod installer;
mod launch;
mod live_transcript;
mod polls;
pub mod provider;
pub mod questions;
mod readiness;
mod recovery;
pub mod routes;
mod session;
pub mod transcript;

pub(crate) const REGISTRATION: AgentRegistration = AgentRegistration {
    descriptor: &descriptor::DESCRIPTOR,
    installer: &installer::INSTALLER,
    current_session: Some(commands::current_session),
};

/// The name of ReviewQ's MCP server in Codex: its key in the `.mcp.json` of the Codex plugin
/// ReviewQ installs, and the name Codex reports its startup under.
pub const MCP_SERVER: &str = "reviewq";

/// Codex answered with an error or a reply ReviewQ cannot read, so asking again gets the same
/// answer.
const UNUSABLE: Error = Error::Provider(ProviderProblem {
    provider: DESCRIPTOR.id,
    kind: ProblemKind::Unusable,
    message: Cow::Borrowed(DESCRIPTOR.texts.unusable),
    retry_after: None,
});

pub struct Codex {
    executable: PathBuf,
    profile: AbsolutePath,
    hook_command: Option<String>,
    trust_record: Option<hooks::trust::TrustRecord>,
    last_hook_check: hooks::trust::LastCheck,
    connection: connection::Connection,
    question_proofs: tokio::sync::Semaphore,
    capacity: tokio::sync::Mutex<Option<(std::time::Instant, recovery::Usage)>>,
    turn_settings: Option<(String, String)>,
    turn_lookups: live_transcript::turn_lookup::TurnLookups,
    document: std::sync::Arc<tokio::sync::Mutex<Option<live_transcript::reads::PreparedDocument>>>,
    restore_grace: std::time::Duration,
    /// The program and home folder as configured, which reopen a thread in a terminal.
    terminal: TerminalProgram,
    /// The routes its hooks, `reviewq link`, `reviewq action` and the installer call.
    routes: Vec<Route>,
}

impl Codex {
    /// Selects one provider executable and profile without starting a host or a turn.
    pub fn new(
        executable: PathBuf,
        profile: PathBuf,
        turn_settings: Option<(String, String)>,
    ) -> Result<Self, Error> {
        let terminal = TerminalProgram {
            executable: executable.clone(),
            home: profile.clone(),
            home_is_explicit: true,
            wsl_distribution: None,
        };
        let executable = executable.canonicalize().map_err(|_| Error::Unavailable)?;
        if !executable.is_file() {
            return Err(Error::InvalidRequest);
        }
        let profile = profile.canonicalize().map_err(|_| Error::Unavailable)?;
        let owner = connection::home_owner(&profile)?;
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
            connection: connection::Connection::new(executable.clone(), profile.clone(), owner),
            executable,
            hook_command: None,
            trust_record: None,
            last_hook_check: Default::default(),
            question_proofs: tokio::sync::Semaphore::new(4),
            capacity: tokio::sync::Mutex::new(None),
            profile: AbsolutePath::from_canonical(profile).map_err(|_| Error::InvalidRequest)?,
            turn_settings,
            turn_lookups: live_transcript::turn_lookup::TurnLookups::default(),
            document: Default::default(),
            restore_grace: attention::RESTORE_GRACE,
            terminal,
            routes: Vec::new(),
        })
    }

    /// Names the WSL distribution a Windows terminal opens a thread in.
    pub fn with_wsl_distribution(mut self, distribution: Option<String>) -> Self {
        self.terminal.wsl_distribution = distribution;
        self
    }

    /// Names the command of ReviewQ's own hooks in this profile, which `approve_hooks` may
    /// trust. Only the installed service knows it.
    pub fn with_hook_command(mut self, command: Option<String>) -> Self {
        self.hook_command = command;
        self
    }

    /// Names where ReviewQ keeps when it last wrote Codex's trust in its hooks: `read` gives
    /// that time, and `note` records a new write made no earlier than the time it is given.
    /// Only the installed service has the record, whose owner keeps its format.
    pub fn with_trust_record<R, N>(mut self, record: Option<(R, N)>) -> Self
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

    /// Codex, serving its routes over `core` and the review sources `sources`.
    pub fn serving(self, core: &Core, sources: Arc<settings::State>) -> Arc<Self> {
        Arc::new_cyclic(|codex| Self {
            routes: routes::routes(core, sources, codex.clone()),
            ..self
        })
    }
}
