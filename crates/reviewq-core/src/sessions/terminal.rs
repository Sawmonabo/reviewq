//! Reopening a session in a terminal: the checks core runs before it asks the session's agent,
//! and what every agent builds its command from: its program and home folder resolved again,
//! the shell quoting, and the Windows terminal it may open in.

use std::path::{Path, PathBuf};

use reviewq_platform::terminal::open_in_windows_terminal;
use reviewq_protocol::api::sessions::{HostProviderDto, TerminalHandoff, TerminalResult};
use reviewq_protocol::ids::{ResourceId, RunId, SessionKey};

use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::sessions::Sessions;
use crate::sessions::identity::HostProvider;
use crate::transcripts::TranscriptSession;

/// An agent's program and home folder as configured, which each hand-off resolves again, so
/// that a program updated in place is found where it is now; whether the home folder was named
/// explicitly; and the WSL distribution a Windows terminal opens the session in.
pub struct TerminalProgram {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub home_is_explicit: bool,
    pub wsl_distribution: Option<String>,
}

impl TerminalProgram {
    /// The program as it resolves now for `session`, or the hand-off that refuses: the home
    /// folder must resolve (`Unavailable`) and be the session's, and the program must be a
    /// file (`ConfigureProvider`).
    pub async fn resolve<'a>(
        &'a self,
        session: &'a TranscriptSession,
    ) -> Result<Result<ResolvedProgram<'a>, TerminalHandoff>, Error> {
        let home = tokio::fs::canonicalize(&self.home)
            .await
            .map_err(|_| Error::Unavailable)?;
        if home != session.binding.identity().profile().as_path() {
            return Ok(Err(TerminalHandoff::ConfigureProvider));
        }
        let Ok(executable) = tokio::fs::canonicalize(&self.executable).await else {
            return Ok(Err(TerminalHandoff::ConfigureProvider));
        };
        if !executable.is_file() {
            return Ok(Err(TerminalHandoff::ConfigureProvider));
        }
        Ok(Ok(ResolvedProgram {
            executable,
            config_dir: self.home_is_explicit.then_some(home),
            cwd: session.binding.cwd().as_path(),
            wsl_distribution: self.wsl_distribution.as_deref(),
        }))
    }
}

/// An agent's program resolved for one session's hand-off.
pub struct ResolvedProgram<'a> {
    /// The program's file.
    pub executable: PathBuf,
    /// The home folder the program is told, when it was named explicitly.
    pub config_dir: Option<PathBuf>,
    /// The session's checkout.
    pub cwd: &'a Path,
    wsl_distribution: Option<&'a str>,
}

impl ResolvedProgram<'_> {
    /// The shell command that runs the program with `operation` and `argument` in the
    /// session's checkout, with the home folder set as `variable` when it was named and unset
    /// otherwise; opened in a Windows terminal when `open` asks and a distribution is known.
    pub async fn hand_off(
        &self,
        variable: &str,
        operation: &str,
        argument: &str,
        open: bool,
    ) -> Result<TerminalHandoff, Error> {
        let cwd = utf8(self.cwd)?;
        let assignment;
        let mut argv = if let Some(config_dir) = &self.config_dir {
            assignment = format!("{variable}={}", utf8(config_dir)?);
            vec!["env", &assignment]
        } else {
            vec!["env", "-u", variable]
        };
        argv.extend([utf8(&self.executable)?, operation, argument]);
        let command = format!(
            "cd {} && {}",
            shlex::try_quote(cwd).map_err(|_| Error::Unavailable)?,
            shlex::try_join(argv.iter().copied()).map_err(|_| Error::Unavailable)?
        );
        let opened = if open && let Some(distro) = self.wsl_distribution {
            open_in_windows_terminal(distro, cwd, &argv).await
        } else {
            false
        };
        Ok(TerminalHandoff::Command { command, opened })
    }
}

impl Sessions<'_> {
    /// How `session` of `run` is reopened in a terminal, opened in one when `open` asks. A
    /// subagent is inspected through its parent, a checkout that is gone is restored first, a
    /// session ID that is not a canonical UUID is a `Conflict`, and an agent without its
    /// program asks to be configured; only then does the session's agent answer.
    pub async fn terminal(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        open: bool,
    ) -> Result<Snapshot<TerminalResult>, Error> {
        let found = self
            .core
            .transcripts()
            .session(actor, run.clone(), session.clone())
            .await?;
        let identity = found.value.binding.identity();
        let provider = match identity.provider() {
            HostProvider::Codex => HostProviderDto::Codex,
            HostProvider::Claude => HostProviderDto::Claude,
        };
        let agent_session_id =
            ResourceId::new(identity.native_id().as_str()).map_err(|_| Error::Internal)?;
        let handoff = self.handoff(&found.value, open).await?;
        Ok(Snapshot {
            value: TerminalResult {
                run_id: run,
                session_key: session,
                provider,
                agent_session_id,
                handoff,
            },
            cursor: found.cursor,
        })
    }

    async fn handoff(
        &self,
        session: &TranscriptSession,
        open: bool,
    ) -> Result<TerminalHandoff, Error> {
        if session.parent.is_some() {
            return Ok(TerminalHandoff::InspectParent);
        }
        let cwd = session.binding.cwd().as_path();
        if !tokio::fs::canonicalize(cwd)
            .await
            .is_ok_and(|path| path == cwd && path.is_dir())
        {
            return Ok(TerminalHandoff::RestoreCheckout);
        }
        let identity = session.binding.identity();
        let id = identity.native_id().as_str();
        if !uuid::Uuid::parse_str(id)
            .is_ok_and(|value| !value.is_nil() && value.hyphenated().to_string() == id)
        {
            return Err(Error::Conflict);
        }
        let agent = &self
            .core
            .providers()?
            .agents()
            .get(identity.provider())?
            .provider;
        if !agent.has_program() {
            return Ok(TerminalHandoff::ConfigureProvider);
        }
        agent.sessions().terminal(session, open).await
    }
}

fn utf8(path: &Path) -> Result<&str, Error> {
    path.to_str().ok_or(Error::Unavailable)
}
