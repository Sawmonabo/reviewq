//! The process hosting each companion generation, as its heartbeats name it, and when a
//! stored companion's host is proven dead. `ClaudeHost::is_dead` is the one test of death;
//! this module only decides which stored hosts it may be asked about.

use rusqlite::{Connection, OptionalExtension, Row};

use crate::Error;
use crate::sessions::ClaudeHost;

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

/// The heartbeat upsert's host assignments over `claude_plugin_sessions`. `excluded` is the
/// report, which names its host as `?3` to `?6`; its `host_since_ms` is the report's time
/// whenever it names a host. Every other name is the stored row as it was.
pub(crate) fn upsert() -> String {
    format!(
        "trust_state=CASE WHEN {SAME} AND (trust_state='trusted'
             OR excluded.host_since_ms-host_since_ms>={TRUST_AFTER_MS})
           THEN 'trusted' ELSE 'untrusted' END,
         host_since_ms=CASE WHEN {SAME} THEN host_since_ms ELSE excluded.host_since_ms END,
         host_pid=excluded.host_pid, host_start=excluded.host_start,
         host_boot=excluded.host_boot, host_namespace=excluded.host_namespace"
    )
}

/// The stored plugin session's host columns, in the order `trusted` reads them, over the
/// alias `c` for `claude_plugin_sessions`.
pub(crate) const COLUMNS: &str =
    "c.trust_state='trusted', c.host_pid, c.host_start, c.host_boot, c.host_namespace";

/// The trusted host in the five `COLUMNS` starting at `first`, or `None`.
pub(crate) fn trusted(row: &Row<'_>, first: usize) -> rusqlite::Result<Option<ClaudeHost>> {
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
pub(crate) fn dead_generation(db: &Connection, session: &str) -> Result<Option<String>, Error> {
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

/// The report's host as the upsert's `?3` to `?6`, or all `NULL` without one or when it is
/// not on this service's own boot and pid namespace now, so a stored host can be proven dead.
pub(crate) type HostParams<'a> = (Option<i64>, Option<i64>, Option<&'a str>, Option<&'a str>);

pub(crate) fn params(host: Option<&ClaudeHost>) -> HostParams<'_> {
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
