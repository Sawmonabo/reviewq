//! The user manager and its journal, through `systemctl --user`, `journalctl` and
//! `systemd-run --user`. Every command runs within `LIMITS`.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;

use reviewq_utils::process::Limits;
use tokio::process::Command;

use crate::{Error, process::run_command};

/// The bounds of every lifecycle command: 25 seconds and 512 KiB of output, with no error
/// output unless the caller asks for it.
pub const LIMITS: Limits = Limits {
    time: Some(Duration::from_secs(25)),
    output: 512 * 1024,
    errors: None,
};

/// Runs `systemctl --user --no-pager <args>`: whether it succeeded and its trimmed output, or,
/// unless `allow_failure`, its failure.
pub async fn systemctl(args: &[&str], allow_failure: bool) -> Result<(bool, String), Error> {
    let mut command = Command::new("systemctl");
    command.args(["--user", "--no-pager"]).args(args);
    Ok(run_command(command, false).await?.checked(allow_failure)?)
}

/// The user manager's version as it reports it, or the failure when it does not answer.
pub async fn manager_version() -> Result<String, Error> {
    Ok(systemctl(&["show", "--property=Version", "--value"], false)
        .await?
        .1)
}

/// Whether `unit` is enabled, and whether it is active or on its way there.
pub async fn unit_state(unit: &str) -> Result<(bool, bool), Error> {
    let (_, enabled) = systemctl(&["is-enabled", unit], true).await?;
    let (_, active) = systemctl(&["is-active", unit], true).await?;
    Ok((
        enabled == "enabled",
        matches!(active.as_str(), "active" | "activating" | "reloading"),
    ))
}

/// Whether `unit` is in the failed state, as after its start limit was hit.
pub async fn failed(unit: &str) -> Result<bool, Error> {
    Ok(systemctl(&["is-failed", unit], true).await?.1 == "failed")
}

/// The file the user manager loads `unit` from, or `None` when it names none. An instance
/// reports its template's file.
pub async fn fragment_path(unit: &str) -> Result<Option<PathBuf>, Error> {
    let (success, location) =
        systemctl(&["show", unit, "--property=FragmentPath", "--value"], true).await?;
    Ok((success && !location.is_empty()).then(|| PathBuf::from(location)))
}

pub async fn daemon_reload() -> Result<(), Error> {
    systemctl(&["daemon-reload"], false).await?;
    Ok(())
}

/// Runs `systemctl --user <verb> <unit>` and fails when it does.
pub async fn control(verb: &str, unit: &str) -> Result<(), Error> {
    systemctl(&[verb, unit], false).await?;
    Ok(())
}

/// Asks the user manager to start `unit` and returns without waiting. A start asked for while
/// a stop runs is queued after it.
pub async fn start_without_waiting(unit: &str) -> Result<(), Error> {
    systemctl(&["--no-block", "start", unit], false).await?;
    Ok(())
}

/// Asks the user manager to stop `unit` and returns without waiting for the stop.
pub async fn stop_without_waiting(unit: &str) -> Result<(), Error> {
    systemctl(&["--no-block", "stop", unit], false).await?;
    Ok(())
}

/// The last `lines` journal entries of `units`, each a unit name or pattern.
pub async fn journal(units: &[&str], lines: u32) -> Result<String, Error> {
    // Without `--user`, every journal this user can read is searched, so the units' entries
    // are found where the user manager logs to the system journal as well.
    let mut command = Command::new("journalctl");
    for unit in units {
        command.args(["--user-unit", unit]);
    }
    command
        .args(["--lines", &lines.to_string(), "--no-pager"])
        // Each line carries its time, so earlier stops and starts do not read as one loop.
        .args(["--no-hostname", "--output", "short"]);
    Ok(run_command(command, false).await?.checked(false)?.1)
}

/// Starts `argv` as the transient user service `unit`, collected once it ends, with a private
/// umask, each of `environment` set and each of `unset` removed. Answers whether the user
/// manager accepted it.
pub async fn run_transient(
    unit: &str,
    environment: &[(&str, &OsStr)],
    unset: &[&str],
    argv: &[&OsStr],
) -> Result<bool, Error> {
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--unit",
        unit,
        "--collect",
        "--quiet",
        "--service-type=exec",
        "--property=UMask=0077",
    ]);
    for (key, value) in environment {
        let mut argument = OsString::from(format!("--setenv={key}="));
        argument.push(value);
        command.arg(argument);
    }
    for key in unset {
        command.arg(format!("--property=UnsetEnvironment={key}"));
    }
    command.arg("--").args(argv);
    Ok(run_command(command, false).await?.checked(true)?.0)
}
