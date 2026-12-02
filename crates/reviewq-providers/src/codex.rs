use std::borrow::Cow;
use std::path::PathBuf;

use reviewq_core::Error;
use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_utils::fs::AbsolutePath;

mod attention;
mod caller;
mod catalog;
mod children;
mod connection;
mod delivery;
mod history;
mod history_navigation;
mod history_reads;
mod history_search;
mod hook_reload;
mod hook_trust;
mod launch;
mod live;
mod questions;
mod recovery;
mod session;
mod turn_lookup;
mod workflow;

pub use caller::CodexSessions;
pub use hook_trust::{HookRevocation, approve_hooks, revoke_hooks};

/// The name of ReviewQ's MCP server in Codex: its key in the `.mcp.json` of the Codex plugin
/// ReviewQ installs, and the name Codex reports its startup under.
pub const MCP_SERVER: &str = "reviewq";

/// Codex answered with an error or a reply ReviewQ cannot read, so asking again gets the same
/// answer.
const UNUSABLE: Error = Error::Provider(ProviderProblem {
    provider: "codex",
    kind: ProblemKind::Unusable,
    message: Cow::Borrowed(
        "Codex answered with an error or a reply ReviewQ cannot read. Check that Codex and ReviewQ are up to date.",
    ),
    retry_after: None,
});

pub struct Codex {
    executable: PathBuf,
    profile: AbsolutePath,
    hook_command: Option<String>,
    trust_record: Option<hook_trust::TrustRecord>,
    last_hook_check: hook_trust::LastCheck,
    connection: connection::Connection,
    question_proofs: tokio::sync::Semaphore,
    capacity: tokio::sync::Mutex<Option<(std::time::Instant, recovery::Usage)>>,
    turn_settings: Option<(String, String)>,
    turn_lookups: turn_lookup::TurnLookups,
    document: std::sync::Arc<tokio::sync::Mutex<Option<history_reads::PreparedDocument>>>,
    restore_grace: std::time::Duration,
}

impl Codex {
    /// Selects one provider executable and profile without starting a host or a turn.
    pub fn new(
        executable: PathBuf,
        profile: PathBuf,
        turn_settings: Option<(String, String)>,
    ) -> Result<Self, Error> {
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
            turn_lookups: turn_lookup::TurnLookups::default(),
            document: Default::default(),
            restore_grace: attention::RESTORE_GRACE,
        })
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
        self.trust_record = record.map(|(read, note)| hook_trust::TrustRecord {
            read: Box::new(read),
            note: Box::new(note),
        });
        self
    }
}
