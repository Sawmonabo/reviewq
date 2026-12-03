//! Running a lifecycle command within `systemd::LIMITS`, and what `/proc` says about a process:
//! the one reader of that format, for the hosts that must prove one ended. Only absence proves
//! anything: a process that exists says nothing about whether the work it hosted is still
//! there.

use std::fs::{self, File};
use std::io::{self, ErrorKind};

use reviewq_utils::hash::sha256_reader;
use reviewq_utils::process::{self, Limits, Output, TextOutput};
use tokio::process::Command;

use crate::{Error, systemd::LIMITS};

/// One process of one boot, as this service reads it: its pid in this service's pid namespace,
/// its start time and the boot. It proves the process gone on another boot, or once `ended`
/// proves it; nothing else proves anything.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time: u64,
    pub boot_id: String,
}

impl ProcessIdentity {
    /// Process `pid` as it runs now, or `None` when its start time or the boot cannot be read.
    pub fn of(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            start_time: start_time(pid)?,
            boot_id: boot_id()?,
        })
    }

    /// Whether the process is proven gone: this service runs on another boot now, or the
    /// process of this boot ended.
    pub fn gone(&self) -> bool {
        match boot_id() {
            None => false,
            Some(boot) if boot != self.boot_id => true,
            Some(_) => ended(self.pid, Some(self.start_time)),
        }
    }

    /// The stored text, `pid:start_time:boot_id`.
    pub fn to_text(&self) -> String {
        format!("{}:{}:{}", self.pid, self.start_time, self.boot_id)
    }

    /// Reads the stored text back, or `None` when it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ':');
        let pid = parts.next()?.parse().ok()?;
        let start_time = parts.next()?.parse().ok()?;
        let boot_id = parts.next().filter(|boot| !boot.is_empty())?.to_owned();
        Some(Self {
            pid,
            start_time,
            boot_id,
        })
    }
}

/// Runs `command` without input within `LIMITS`, keeping the first 64 KiB of its error output
/// when `errors`, and reads what it printed as text.
pub async fn run_command(command: Command, errors: bool) -> Result<TextOutput, Error> {
    let limits = Limits {
        errors: errors.then_some(64 * 1024),
        ..LIMITS
    };
    Ok(process::run(command, limits)
        .await
        .and_then(Output::into_text)?)
}

/// `/proc/sys/kernel/random/boot_id`, which names this boot of the machine, or `None` when it
/// cannot be read.
pub fn boot_id() -> Option<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(boot.trim().to_owned())
}

/// The `/proc/self/ns/pid` link, which names the pid namespace this process reads pids in, or
/// `None` when it cannot be read.
pub fn pid_namespace() -> Option<String> {
    Some(
        fs::read_link("/proc/self/ns/pid")
            .ok()?
            .to_str()?
            .to_owned(),
    )
}

/// When process `pid` started, in clock ticks after boot, or `None` when it cannot be read.
pub fn start_time(pid: u32) -> Option<u64> {
    stat(pid).ok()?.map(|(_, start_time)| start_time)
}

/// Whether process `pid` of this boot, read in this process's pid namespace, is proven to have
/// ended: its `/proc/<pid>/stat` is missing, names a start time other than `start_time` when one
/// is given, or shows a zombie (`Z`) or dead (`X`) process. Anything unreadable or unclear
/// proves nothing.
pub fn ended(pid: u32, start_time: Option<u64>) -> bool {
    match stat(pid) {
        Err(error) => error.kind() == ErrorKind::NotFound,
        Ok(Some((state, started))) => {
            start_time.is_some_and(|start| start != started) || matches!(state, 'Z' | 'X')
        }
        Ok(None) => false,
    }
}

/// The SHA-256 digest of the running program's file.
pub fn executable_digest() -> io::Result<[u8; 32]> {
    sha256_reader(&mut File::open("/proc/self/exe")?)
}

/// The state and start time in `/proc/<pid>/stat`, read after the last `)` because the command
/// name before it may hold spaces and parentheses; `None` when the text does not parse.
fn stat(pid: u32) -> io::Result<Option<(char, u64)>> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let Some((_, rest)) = text.rsplit_once(')') else {
        return Ok(None);
    };
    let mut fields = rest.split_whitespace();
    // Fields 3 to 22: the state, then 18 more up to the start time.
    let state = fields.next().and_then(|field| field.chars().next());
    let start = fields.nth(18).and_then(|field| field.parse().ok());
    Ok(state.zip(start))
}
