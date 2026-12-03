//! Argument-vector launch and exact shell-quoted commands for native conversations.

use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use reviewq_agents::providers::claude::descriptor::DESCRIPTOR as CLAUDE;
use reviewq_agents::providers::claude::jobs::{Job, JobKind, claude_job, program_command};
use reviewq_agents::providers::codex::descriptor::DESCRIPTOR as CODEX;
use reviewq_core::Error;
use reviewq_core::sessions::NativeTerminal;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::transcripts::TranscriptSession;
use reviewq_platform::terminal::open_in_windows_terminal;
use reviewq_protocol::api::sessions::TerminalHandoff;

pub struct Terminal {
    codex: Option<TerminalProvider>,
    claude: Option<TerminalProvider>,
    wsl_distribution: Option<String>,
}

pub struct TerminalProvider {
    pub executable: PathBuf,
    pub profile: PathBuf,
    pub profile_is_explicit: bool,
}

impl Terminal {
    pub fn new(
        codex: Option<TerminalProvider>,
        claude: Option<TerminalProvider>,
        wsl_distribution: Option<String>,
    ) -> Self {
        Self {
            codex,
            claude,
            wsl_distribution,
        }
    }
}

impl NativeTerminal for Terminal {
    fn terminal(
        &self,
        session: TranscriptSession,
        open: bool,
    ) -> BoxFuture<'_, Result<TerminalHandoff, Error>> {
        Box::pin(async move {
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
            let native = session.binding.identity();
            let id = native.native_id().as_str();
            if !uuid::Uuid::parse_str(id)
                .is_ok_and(|value| !value.is_nil() && value.hyphenated().to_string() == id)
            {
                return Err(Error::Conflict);
            }
            let (provider, root_variable) = match native.provider() {
                HostProvider::Codex => (self.codex.as_ref(), CODEX.home.variable),
                HostProvider::Claude => (self.claude.as_ref(), CLAUDE.home.variable),
            };
            let Some(provider) = provider else {
                return Ok(TerminalHandoff::ConfigureProvider);
            };
            let profile = tokio::fs::canonicalize(&provider.profile)
                .await
                .map_err(|_| Error::Unavailable)?;
            if profile != native.profile().as_path() {
                return Ok(TerminalHandoff::ConfigureProvider);
            }
            let Ok(executable) = tokio::fs::canonicalize(&provider.executable).await else {
                return Ok(TerminalHandoff::ConfigureProvider);
            };
            if !executable.is_file() {
                return Ok(TerminalHandoff::ConfigureProvider);
            }
            let config_dir = provider.profile_is_explicit.then_some(profile.as_path());
            let (operation, argument) = match native.provider() {
                HostProvider::Codex => ("resume", id.to_owned()),
                HostProvider::Claude => {
                    match claude_job(program_command(&executable, config_dir, cwd), cwd, id).await?
                    {
                        Some(Job {
                            kind: JobKind::Interactive,
                            pid: Some(_),
                            ..
                        }) => return Ok(TerminalHandoff::ForegroundClaude),
                        Some(Job {
                            kind: JobKind::Background,
                            id: Some(job),
                            pid: Some(_),
                            ..
                        }) => ("attach", job),
                        _ => ("--resume", id.to_owned()),
                    }
                }
            };
            let cwd = utf8(cwd)?;
            let assignment;
            let mut argv = if let Some(config_dir) = config_dir {
                assignment = format!("{root_variable}={}", utf8(config_dir)?);
                vec!["env", &assignment]
            } else {
                vec!["env", "-u", root_variable]
            };
            argv.extend([utf8(&executable)?, operation, &argument]);
            let command = format!(
                "cd {} && {}",
                shlex::try_quote(cwd).map_err(|_| Error::Unavailable)?,
                shlex::try_join(argv.iter().copied()).map_err(|_| Error::Unavailable)?
            );
            let opened = if open && let Some(distro) = &self.wsl_distribution {
                open_in_windows_terminal(distro, cwd, &argv).await
            } else {
                false
            };
            Ok(TerminalHandoff::Command { command, opened })
        })
    }
}

fn utf8(path: &Path) -> Result<&str, Error> {
    path.to_str().ok_or(Error::Unavailable)
}
