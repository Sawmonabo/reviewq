use std::path::Path;
use std::time::Duration;

use reviewq_core::providers::agents::installer::UnitSetting;
use reviewq_core::providers::agents::installer::files::refused;
use reviewq_daemon::endpoint::read_endpoint_with_build;
use reviewq_daemon::runtime_settings;
use reviewq_platform::desktop::{DesktopOutcome, notify_send_arguments};
use reviewq_platform::folders::find_executable;
use reviewq_platform::{process::run_command, systemd};
use reviewq_transport::ServiceIdentity;
use tokio::process::Command;

use crate::install::{self, Failure, paths::Paths};
use crate::{cli::Open, native_client, runtime};

pub(crate) const UNIT: &str = "reviewq.service";
/// The start door's socket unit. Each connection to it starts one `reviewq start-door`.
pub(crate) const START_SOCKET: &str = "reviewq-start.socket";
/// An instance of the start door's per-connection template, named only to ask the user
/// manager which file the template loads from.
const START_DOOR_INSTANCE: &str = "reviewq-start@check.service";
/// Every running start door connection.
pub(crate) const START_DOOR_INSTANCES: &str = "reviewq-start@*.service";
/// The transient service the dashboard's uninstall runs in, outside `reviewq.service`.
pub(crate) const UNINSTALL_JOB: &str = "reviewq-uninstall";
/// The service unit from `template`, with each agent's setting in place of its
/// `Environment=@<agent>@` line, given in the list's order as the agent's ID and setting.
pub(crate) fn unit(
    paths: &Paths,
    template: &Path,
    agents: &[(&str, UnitSetting)],
) -> Result<Vec<u8>, Failure> {
    let mut text = std::fs::read_to_string(template)?;
    replace_once(&mut text, "@executable@", &executable(paths)?)?;
    for (placeholder, key, value) in [
        ("@home@", "HOME=", paths.home.clone()),
        (
            "@data@",
            "XDG_DATA_HOME=",
            paths
                .profile
                .parent()
                .ok_or("Missing data root.")?
                .to_path_buf(),
        ),
        ("@config@", "XDG_CONFIG_HOME=", paths.config_home.clone()),
        ("@state@", "XDG_STATE_HOME=", paths.state_home.clone()),
    ] {
        replace_once(&mut text, placeholder, &unit_arg(key, &value)?)?;
    }
    for (id, setting) in agents {
        let line = match &setting.value {
            Some(path) => format!(
                "Environment={}",
                unit_arg(&format!("{}=", setting.key), path)?
            ),
            None => format!("UnsetEnvironment={}", setting.key),
        };
        replace_once(&mut text, &format!("Environment=@{id}@"), &line)?;
    }
    Ok(text.into_bytes())
}

/// Whether `unit` names a home in the agent's variable `key`: no line unsets it.
pub(crate) fn unit_names(unit: &[u8], key: &str) -> bool {
    let unset = format!("UnsetEnvironment={key}");
    !unit
        .split(|byte| *byte == b'\n')
        .any(|line| line == unset.as_bytes())
}

/// The installed launcher's executable as a quoted unit argument, for every `ExecStart`.
pub(crate) fn executable(paths: &Paths) -> Result<String, Failure> {
    unit_arg("", &paths.profile.join("current/bin/reviewq"))
}

fn unit_arg(key: &str, path: &Path) -> Result<String, Failure> {
    let value = path
        .to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or("A service path must be UTF-8 without control characters.")?;
    Ok(format!(
        "\"{key}{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}

fn replace_once(text: &mut String, placeholder: &str, value: &str) -> Result<(), Failure> {
    if text.matches(placeholder).count() != 1 {
        return Err(format!("Invalid service template placeholder {placeholder}.").into());
    }
    *text = text.replace(placeholder, value);
    Ok(())
}

/// The oldest systemd that loads ReviewQ's units: the `:` their `ExecStart` begins with
/// arrived in 242, after every other setting they use.
const OLDEST_SYSTEMD: u32 = 242;

/// Fails when the user manager does not answer or is too old to load ReviewQ's units, so an
/// install there stops before it writes one. A version ReviewQ cannot read passes.
pub(crate) async fn loads_unit() -> Result<(), Failure> {
    let digits: String = systemd::manager_version()
        .await?
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    match digits.parse::<u32>() {
        Ok(found) if found < OLDEST_SYSTEMD => Err(format!(
            "ReviewQ needs systemd {OLDEST_SYSTEMD} or newer, and this machine has {found}."
        )
        .into()),
        _ => Ok(()),
    }
}

/// Fails when the user manager loads ReviewQ's service, start socket or start door template
/// from a file other than the one ReviewQ installs. An instance reports its template's file.
pub(crate) async fn unit_location(paths: &Paths) -> Result<(), Failure> {
    for (unit, path) in [
        (UNIT, &paths.unit),
        (START_SOCKET, &paths.start_socket),
        (START_DOOR_INSTANCE, &paths.start_door),
    ] {
        if let Some(location) = systemd::fragment_path(unit).await?
            && location != *path
        {
            return Err(refused(format!(
                "Preserved the unrelated unit at {}",
                location.display()
            )));
        }
    }
    Ok(())
}

/// Whether `reviewq.service` starts at login, and whether it is running now.
pub(crate) async fn state() -> Result<(bool, bool), Failure> {
    Ok(systemd::unit_state(UNIT).await?)
}

pub(crate) async fn switch(verb: &str) -> Result<(), Failure> {
    Ok(systemd::control(verb, UNIT).await?)
}

pub(crate) enum StartupCheck {
    Identity,
    Recovered,
    Operational,
}

pub(crate) async fn ready(
    paths: &Paths,
    digest: &str,
    schema: i64,
    check: StartupCheck,
) -> Result<ServiceIdentity, Failure> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let executable = paths.profile.join("current/bin/reviewq").canonicalize()?;
    let client = native_client::client()?;
    loop {
        let (found, pid) =
            systemd::systemctl(&["show", UNIT, "--property=MainPID", "--value"], true).await?;
        if found
            && let Ok(pid) = pid.parse::<u32>()
            && pid != 0
            && std::fs::read_link(format!("/proc/{pid}/exe"))
                .is_ok_and(|running| running == executable)
            && let Ok(endpoint) = read_endpoint_with_build(&paths.profile, digest)
        {
            let status = native_client::signed(&client, &endpoint, "GET", "/api/v1/status", b"");
            if let Ok(Ok(bytes)) = tokio::time::timeout_at(deadline, status).await {
                let ready = native_client::verify_service(&endpoint, &bytes)?;
                let identity = endpoint.identity().clone();
                if identity.store_schema != schema || identity.store_application_id != 0x5256_5132 {
                    return Err("The service opened an unexpected store format.".into());
                }
                let confirmed = match check {
                    StartupCheck::Identity => true,
                    StartupCheck::Recovered => ready.recovery_complete,
                    StartupCheck::Operational => ready.ready,
                };
                if confirmed {
                    return Ok(identity);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(
                "ReviewQ did not become ready in 15 seconds. Run `reviewq logs` to see why.".into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(125)).await;
    }
}

pub(crate) async fn operate(start: bool) -> Result<(), Failure> {
    let paths = Paths::resolve()?;
    let _lock = paths.lock()?;
    let record = install::active(&paths)?;
    systemd::manager_version().await?;
    unit_location(&paths).await?;
    if start {
        ensure_running(&paths, &record).await?;
        println!("ReviewQ is running.");
    } else {
        switch("stop").await?;
        println!("ReviewQ is stopped.");
    }
    Ok(())
}

async fn ensure_running(paths: &Paths, record: &install::Release) -> Result<(), Failure> {
    runtime_settings::Settings::load(&paths.profile, false)?;
    if let Err(error) = install::start_door::repair(paths).await {
        eprintln!("ReviewQ's Start button may not work: {error}");
    }
    if !state().await?.1 {
        // The user manager logs why a start failed, and `reviewq logs` shows it.
        switch("start")
            .await
            .map_err(|_| "ReviewQ did not start. Run `reviewq logs` to see why.")?;
    }
    ready(
        paths,
        &record.binary,
        record.store,
        StartupCheck::Operational,
    )
    .await?;
    Ok(())
}

pub(crate) async fn open(
    profile: Option<std::path::PathBuf>,
    options: Open,
) -> Result<(), Failure> {
    let installed_lookup = profile.is_none();
    let profile = runtime::profile(profile)?;
    if installed_lookup {
        let paths = Paths::resolve()?;
        if let Some(record) = install::installed(&paths)? {
            let _lock = paths.lock()?;
            let current = install::active(&paths)?;
            if current != record {
                return Err("The active installation changed. Retry opening ReviewQ.".into());
            }
            systemd::manager_version().await?;
            unit_location(&paths).await?;
            ensure_running(&paths, &current).await?;
        }
    }
    native_client::open(&profile, options).await
}

pub(crate) async fn logs() -> Result<(), Failure> {
    let paths = Paths::resolve()?;
    install::verify_unit(&paths)?;
    unit_location(&paths).await?;
    // The start door's connections are included, so a failed start from the stopped page shows.
    let text = systemd::journal(&[UNIT, "reviewq-start@*"], 100).await?;
    println!("{text}");
    Ok(())
}

pub(crate) async fn notify() -> Result<(), Failure> {
    let paths = Paths::resolve()?;
    if let Some(release) = install::installed(&paths)?
        && let Some(windows) = release.windows_sender()?
    {
        let identity = ready(
            &paths,
            &release.binary,
            release.store,
            StartupCheck::Operational,
        )
        .await?;
        let endpoint = read_endpoint_with_build(&paths.profile, &identity.build_digest)?;
        match windows.test(endpoint.browser()).await {
            DesktopOutcome::Delivered => {
                println!("The Windows desktop notification service accepted the test.");
                return Ok(());
            }
            DesktopOutcome::NotStarted(_) => {
                return Err("The Windows desktop notification service is unavailable.".into());
            }
            DesktopOutcome::Uncertain(_) => {
                return Err("Windows could not confirm the desktop test notification.".into());
            }
        }
    }
    let binary = find_executable("notify-send")
        .ok_or("The Linux desktop notification client is unavailable.")?;
    capture(
        binary
            .to_str()
            .ok_or("The notification client path is not UTF-8.")?,
        &notify_send_arguments(
            None,
            "ReviewQ test notification",
            "ReviewQ can reach your desktop.",
        ),
        false,
    )
    .await?;
    println!("The desktop notification service accepted the test.");
    Ok(())
}

pub(crate) async fn capture(
    program: &str,
    args: &[String],
    allow_failure: bool,
) -> Result<(bool, String), Failure> {
    let mut command = Command::new(program);
    command.args(args);
    Ok(run_command(command, false).await?.checked(allow_failure)?)
}
