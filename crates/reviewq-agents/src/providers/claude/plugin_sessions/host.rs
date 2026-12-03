//! The process hosting a Claude session, and the one proof that it died. The heartbeat helper
//! names its own parent, the `claude` process that runs the session, and the service reads
//! that process back through `reviewq_platform::process`. The service keeps a host only when it
//! ran on the service's own boot and pid namespace when it was reported (`is_local`), so a
//! later boot proves that host's kernel, and the host with it, has stopped.
//!
//! The process each plugin session's generation names, as its heartbeats report it, is stored
//! in `claude_plugin_sessions`. `ClaudeHost::is_dead` is the one test of death; this module
//! also decides which stored hosts it may be asked about.

use reviewq_core::Error;
use reviewq_platform::process;
use rusqlite::{Connection, OptionalExtension, Row};

/// Longest boot ID or pid namespace accepted, in bytes. A boot ID is a 36-byte UUID and a
/// namespace reads `pid:[<inode>]`.
const MAX_LABEL_BYTES: usize = 64;
/// How far apart two reports of one generation must be before the host they both name is
/// trusted. A helper started through a process of its own for each call would name a new
/// parent each time, so one that names the same process twice, this far apart, names the
/// process that runs the session.
const TRUST_AFTER_MS: i64 = 5_000;
/// The report names the stored generation and the same host: `?12` is the stored generation
/// and `?14` the report's.
const SAME: &str = "(?12=?14 AND excluded.host_pid IS NOT NULL
    AND host_pid IS excluded.host_pid AND host_start IS excluded.host_start
    AND host_boot IS excluded.host_boot AND host_namespace IS excluded.host_namespace)";
/// The stored plugin session's host columns, in the order `trusted` reads them, over the
/// alias `c` for `claude_plugin_sessions`.
pub(super) const COLUMNS: &str =
    "c.trust_state='trusted', c.host_pid, c.host_start, c.host_boot, c.host_namespace";

/// One process, identified across pid reuse, reboots and pid namespaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClaudeHost {
    pub(crate) pid: u32,
    /// Field 22 of `/proc/<pid>/stat`: when the process started, in clock ticks after boot.
    pub(crate) start_time: u64,
    /// `/proc/sys/kernel/random/boot_id` of the machine it runs on.
    pub(crate) boot_id: String,
    /// The `/proc/self/ns/pid` link of the process that read `pid`, which names the pid
    /// namespace that number belongs to.
    pub(crate) pid_namespace: String,
}

impl ClaudeHost {
    /// The process that started this one, or `None` when it cannot be read.
    pub(crate) fn parent() -> Option<Self> {
        Self::of(std::os::unix::process::parent_id())
    }

    /// Process `pid` as this process sees it, or `None` when it cannot be read.
    pub(crate) fn of(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            start_time: process::start_time(pid)?,
            boot_id: process::boot_id()?,
            pid_namespace: process::pid_namespace()?,
        })
    }

    /// Whether the pid names a process and every label fits and none is empty.
    pub(crate) fn is_valid(&self) -> bool {
        self.pid != 0
            && [&self.boot_id, &self.pid_namespace]
                .iter()
                .all(|label| !label.is_empty() && label.len() <= MAX_LABEL_BYTES)
    }

    /// Whether this process names this service's own boot and pid namespace, read now.
    /// Anything unreadable is not.
    pub(crate) fn is_local(&self) -> bool {
        process::boot_id().is_some_and(|boot| boot == self.boot_id)
            && process::pid_namespace().is_some_and(|namespace| namespace == self.pid_namespace)
    }

    /// Whether this host, which was `is_local` when it was reported, is proven dead: this
    /// service now runs on another boot, or on the same boot and pid namespace the process
    /// has ended (`process::ended`). Anything unreadable or unclear, and another pid namespace
    /// on the same boot, proves nothing.
    pub(crate) fn is_dead(&self) -> bool {
        match process::boot_id() {
            None => false,
            Some(boot) if boot != self.boot_id => true,
            Some(_) => {
                process::pid_namespace().is_some_and(|namespace| namespace == self.pid_namespace)
                    && process::ended(self.pid, Some(self.start_time))
            }
        }
    }
}

/// The report's host as the upsert's `?3` to `?6`, or all `NULL` without one or when it is
/// not on this service's own boot and pid namespace now, so a stored host can be proven dead.
pub(super) type HostParams<'a> = (Option<i64>, Option<i64>, Option<&'a str>, Option<&'a str>);

/// The heartbeat upsert's host assignments over `claude_plugin_sessions`. `excluded` is the
/// report, which names its host as `?3` to `?6`; its `host_since_ms` is the report's time
/// whenever it names a host. Every other name is the stored row as it was.
pub(super) fn upsert() -> String {
    format!(
        "trust_state=CASE WHEN {SAME} AND (trust_state='trusted'
             OR excluded.host_since_ms-host_since_ms>={TRUST_AFTER_MS})
           THEN 'trusted' ELSE 'untrusted' END,
         host_since_ms=CASE WHEN {SAME} THEN host_since_ms ELSE excluded.host_since_ms END,
         host_pid=excluded.host_pid, host_start=excluded.host_start,
         host_boot=excluded.host_boot, host_namespace=excluded.host_namespace"
    )
}

/// The trusted host in the five `COLUMNS` starting at `first`, or `None`.
pub(super) fn trusted(row: &Row<'_>, first: usize) -> rusqlite::Result<Option<ClaudeHost>> {
    if !row.get::<_, bool>(first)? {
        return Ok(None);
    }
    let (pid, start): (i64, i64) = (row.get(first + 1)?, row.get(first + 2)?);
    let (Ok(pid), Ok(start_time)) = (u32::try_from(pid), u64::try_from(start)) else {
        return Ok(None);
    };
    Ok(Some(ClaudeHost {
        pid,
        start_time,
        boot_id: row.get(first + 3)?,
        pid_namespace: row.get(first + 4)?,
    }))
}

/// The generation of `session`'s stored companion when its trusted host is proven dead, which
/// every report checks first: a report of that generation is refused, since a generation lives
/// in one process, and a report of another takes the session over at once.
pub(super) fn dead_generation(db: &Connection, session: &str) -> Result<Option<String>, Error> {
    let found = db
        .prepare_cached(&format!(
            "SELECT p.generation, {COLUMNS} FROM claude_plugin_sessions c
             JOIN session_presence p USING(session_key)
             WHERE c.session_key=?1 AND c.trust_state='trusted'"
        ))?
        .query_row([session], |row| {
            Ok((row.get::<_, String>(0)?, trusted(row, 1)?))
        })
        .optional()?;
    Ok(found.and_then(|(generation, host)| {
        host.is_some_and(|host| host.is_dead())
            .then_some(generation)
    }))
}

pub(super) fn params(host: Option<&ClaudeHost>) -> HostParams<'_> {
    let Some((host, start)) = host
        .filter(|host| host.is_local())
        .and_then(|host| Some((host, i64::try_from(host.start_time).ok()?)))
    else {
        return (None, None, None, None);
    };
    (
        Some(i64::from(host.pid)),
        Some(start),
        Some(host.boot_id.as_str()),
        Some(host.pid_namespace.as_str()),
    )
}
