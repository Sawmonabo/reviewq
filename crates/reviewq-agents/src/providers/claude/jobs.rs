//! Claude Code's jobs as `claude agents --json` lists them, the one way the `claude` program
//! is started, and how a session is reopened in a terminal. The list is read as a stream that
//! keeps only the jobs looked for, several launches' in one read; only the settling task's read
//! of launches reads a list of any size, and every other read refuses one past `LIST_LIMIT`.

use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::sessions::terminal::TerminalProgram;
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::TerminalHandoff;
use serde::Deserialize;
use serde::de::{SeqAccess, Visitor};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::descriptor::DESCRIPTOR;

/// How long one read of the job list may take; the list process is stopped then.
const LIST_TIME: Duration = Duration::from_secs(4);
/// The size of each piece of the list handed to the parser.
const PIECE: usize = 8 * 1024;
/// The most bytes of the list a read other than the settling task's takes.
pub(super) const LIST_LIMIT: usize = 256 * 1024;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Job {
    pub(super) session_id: Option<String>,
    cwd: PathBuf,
    pub(crate) kind: JobKind,
    pub(crate) id: Option<String>,
    pub(crate) pid: Option<u32>,
    pub(super) name: Option<String>,
    pub(super) started_at: Option<i64>,
    pub(super) state: Option<JobState>,
    pub(super) status: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum JobKind {
    Interactive,
    Background,
    #[serde(other)]
    Unknown,
}

/// A job's `state`; a state ReviewQ does not know is `Other`.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum JobState {
    Done,
    Failed,
    Stopped,
    #[serde(other)]
    Other,
}

/// Tells the job looked for.
type Matcher = Box<dyn Fn(&Job) -> bool + Send>;

/// A launch's job as it is looked for: by its job, else by its session, else by ReviewQ's name
/// for it.
pub(super) struct WantedJob {
    pub(super) job: Option<String>,
    pub(super) session: Option<String>,
    pub(super) name: Option<String>,
}

/// The job picked from the list, and whether another entry conflicts with it.
struct Picked {
    job: Job,
    conflict: bool,
}

/// The list's bytes as the reading task hands them over, in pieces.
struct Pieces {
    received: mpsc::Receiver<Vec<u8>>,
    piece: Vec<u8>,
    at: usize,
}

impl Read for Pieces {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.piece.len() {
            match self.received.blocking_recv() {
                Some(piece) => (self.piece, self.at) = (piece, 0),
                None => return Ok(0),
            }
        }
        let count = buffer.len().min(self.piece.len() - self.at);
        buffer[..count].copy_from_slice(&self.piece[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

/// Reads the list's array one job at a time, keeping for each matcher the first job it picks,
/// and the job and session IDs of the jobs before it while aliases are checked.
struct Picker {
    matchers: Vec<Matcher>,
    verify_aliases: bool,
}

impl<'de> Visitor<'de> for Picker {
    type Value = Vec<Option<Picked>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of jobs")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut jobs: A) -> Result<Self::Value, A::Error> {
        let mut picked: Vec<Option<Picked>> = self.matchers.iter().map(|_| None).collect();
        let (mut ids, mut sessions) = (HashSet::new(), HashSet::new());
        while let Some(job) = jobs.next_element::<Job>()? {
            let alias = |first: &Job| {
                self.verify_aliases
                    && (first.id.is_some() && first.id == job.id
                        || first.session_id.is_some() && first.session_id == job.session_id)
            };
            for (matches, slot) in self.matchers.iter().zip(&mut picked) {
                match slot {
                    Some(first) => first.conflict |= matches(&job) || alias(&first.job),
                    None if matches(&job) => {
                        let conflict = self.verify_aliases
                            && (job.id.as_ref().is_some_and(|id| ids.contains(id))
                                || job
                                    .session_id
                                    .as_ref()
                                    .is_some_and(|id| sessions.contains(id)));
                        *slot = Some(Picked {
                            job: job.clone(),
                            conflict,
                        });
                    }
                    None => {}
                }
            }
            if self.verify_aliases && picked.iter().any(Option::is_none) {
                ids.extend(job.id);
                sessions.extend(job.session_id);
            }
        }
        Ok(picked)
    }
}

/// The `claude` program run in `cwd` with only the listed variables of the service's
/// environment, and `CLAUDE_CONFIG_DIR` when `config_dir` is given.
pub(crate) fn program_command(executable: &Path, config_dir: Option<&Path>, cwd: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .env_clear()
        .current_dir(cwd)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = config_dir {
        command.env("CLAUDE_CONFIG_DIR", path);
    }
    for key in [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "SHELL",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "COLORTERM",
        "TMPDIR",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "SSH_AUTH_SOCK",
        "WSL_DISTRO_NAME",
        "WSL_INTEROP",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

pub(crate) async fn claude_job(
    command: Command,
    cwd: &Path,
    session_id: &str,
) -> Result<Option<Job>, Error> {
    let session_id = session_id.to_owned();
    find_job(
        command,
        cwd,
        Box::new(move |job| job.session_id.as_deref() == Some(session_id.as_str())),
        false,
        Some(LIST_LIMIT),
    )
    .await
}

/// Finds the unique background job of each launch `wanted` names, in order, from one read of a
/// list of at most `limit` bytes when one is given. A list that cannot be read fails them all;
/// a job that conflicts fails its own launch only.
pub(super) async fn claude_launch_jobs(
    command: Command,
    cwd: &Path,
    wanted: Vec<WantedJob>,
    limit: Option<usize>,
) -> Result<Vec<Result<Option<Job>, Error>>, Error> {
    let matchers = wanted
        .iter()
        .map(|wanted| {
            let WantedJob { job, session, name } = wanted;
            let (job, session, name) = (job.clone(), session.clone(), name.clone());
            Box::new(move |listed: &Job| {
                if let Some(id) = &job {
                    listed.id.as_ref() == Some(id)
                } else if let Some(id) = &session {
                    listed.session_id.as_ref() == Some(id)
                } else {
                    name.is_some() && listed.name == name
                }
            }) as Matcher
        })
        .collect();
    let found = find_jobs(command, cwd, matchers, true, limit).await?;
    Ok(found
        .into_iter()
        .zip(&wanted)
        .map(|(found, wanted)| {
            let job = found?;
            let (session, name) = (wanted.session.as_deref(), wanted.name.as_deref());
            if job.as_ref().is_some_and(|job| {
                !matches!(job.kind, JobKind::Background)
                    || session.is_some_and(|id| job.session_id.as_deref() != Some(id))
                    || (session.is_none()
                        && name.is_some_and(|name| job.name.as_deref() != Some(name)))
            }) {
                return Err(Error::Conflict);
            }
            Ok(job)
        })
        .collect())
}

/// How `session` is reopened in a terminal: a session an interactive job runs is in the
/// foreground already, a background job's is attached, and any other is resumed.
pub(super) async fn terminal(
    program: &TerminalProgram,
    session: &TranscriptSession,
    open: bool,
) -> Result<TerminalHandoff, Error> {
    let program = match program.resolve(session).await? {
        Ok(program) => program,
        Err(refusal) => return Ok(refusal),
    };
    let id = session.binding.identity().agent_session_id().as_str();
    let command = program_command(
        &program.executable,
        program.config_dir.as_deref(),
        program.cwd,
    );
    let (operation, argument) = match claude_job(command, program.cwd, id).await? {
        Some(Job {
            kind: JobKind::Interactive,
            pid: Some(_),
            ..
        }) => return Ok(TerminalHandoff::ForegroundAgent),
        Some(Job {
            kind: JobKind::Background,
            id: Some(job),
            pid: Some(_),
            ..
        }) => ("attach", job),
        _ => ("--resume", id.to_owned()),
    };
    program
        .hand_off(DESCRIPTOR.home.variable, operation, &argument, open)
        .await
}

/// The one job `matches` picks from Claude Code's list of jobs in `cwd`, as `find_jobs` reads it.
async fn find_job(
    command: Command,
    cwd: &Path,
    matches: Matcher,
    verify_aliases: bool,
    limit: Option<usize>,
) -> Result<Option<Job>, Error> {
    find_jobs(command, cwd, vec![matches], verify_aliases, limit)
        .await?
        .pop()
        .unwrap_or(Ok(None))
}

/// The one job each of `matchers` picks from Claude Code's list of jobs in `cwd`, in order, from
/// one read within `LIST_TIME` as a stream that keeps only those jobs. Another job the same
/// matcher also picks, or, with `verify_aliases`, one with the same job or session ID, is a
/// `Conflict` for that matcher. A list longer than `limit` bytes, when one is given, is
/// `PayloadTooLarge`; that, and any other failure to read the list, fails every matcher.
async fn find_jobs(
    mut command: Command,
    cwd: &Path,
    matchers: Vec<Matcher>,
    verify_aliases: bool,
    limit: Option<usize>,
) -> Result<Vec<Result<Option<Job>, Error>>, Error> {
    let mut child = command
        .args(["agents", "--json", "--all", "--cwd"])
        .arg(cwd)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|_| Error::Unavailable)?;
    let mut output = child.stdout.take().ok_or(Error::Unavailable)?;
    let (pieces, received) = mpsc::channel::<Vec<u8>>(4);
    let parsed = tokio::task::spawn_blocking(move || {
        let reader = Pieces {
            received,
            piece: Vec::new(),
            at: 0,
        };
        pick(reader, matchers, verify_aliases)
    });
    // On the bound the pieces' sender and the list process are dropped: the parser reads the
    // end of its input and stops, and the process is stopped.
    let picked = tokio::time::timeout(LIST_TIME, async move {
        let (mut piece, mut total) = (vec![0; PIECE], 0);
        loop {
            let read = output
                .read(&mut piece)
                .await
                .map_err(|_| Error::Unavailable)?;
            total += read;
            if limit.is_some_and(|limit| total > limit) {
                return Err(Error::PayloadTooLarge);
            }
            if read == 0 || pieces.send(piece[..read].to_vec()).await.is_err() {
                break;
            }
        }
        drop(pieces);
        let picked = parsed.await.map_err(|_| Error::Unavailable)??;
        if !child.wait().await.is_ok_and(|value| value.success()) {
            return Err(Error::Unavailable);
        }
        Ok(picked)
    })
    .await
    .map_err(|_| Error::Unavailable)??;
    Ok(picked
        .into_iter()
        .map(|picked| {
            let Some(Picked { job, conflict }) = picked else {
                return Ok(None);
            };
            if conflict
                || job.cwd != cwd
                || job.id.as_ref().is_some_and(|id| {
                    id.is_empty()
                        || id.len() > 64
                        || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
            {
                return Err(Error::Conflict);
            }
            if matches!(job.kind, JobKind::Unknown | JobKind::Background)
                && job.pid.is_some()
                && job.id.is_none()
            {
                return Err(Error::Unavailable);
            }
            Ok(Some(job))
        })
        .collect())
}

/// Picks each matcher's job from the list `reader` gives; a list that does not parse is
/// `Unavailable`.
fn pick(
    reader: impl Read,
    matchers: Vec<Matcher>,
    verify_aliases: bool,
) -> Result<Vec<Option<Picked>>, Error> {
    let mut list = serde_json::Deserializer::from_reader(std::io::BufReader::new(reader));
    let picked = serde::Deserializer::deserialize_seq(
        &mut list,
        Picker {
            matchers,
            verify_aliases,
        },
    )
    .map_err(|_| Error::Unavailable)?;
    list.end().map_err(|_| Error::Unavailable)?;
    Ok(picked)
}
