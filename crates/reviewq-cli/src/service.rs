use std::time::Duration;

use reviewq_daemon::endpoint::{ControlEndpoint, ServiceIdentity, read_endpoint_with_build};
use reviewq_daemon::runtime_settings;
use reviewq_platform::desktop::{DesktopOutcome, notify_send_arguments};
use reviewq_platform::folders::find_executable;
use reviewq_platform::{process::run_command, systemd};
use reviewq_protocol::control::{STATUS, STATUS_QUEUE};
use reviewq_utils::text::with_full_stop;
use tokio::process::Command;

use crate::cli::Open;
use crate::client::{self, Refused};
use crate::install::{self, Failure, folders::Folders, unit};

pub(crate) const UNIT: &str = "reviewq.service";
/// What a wait for the service says when it ends without the service ready.
const NOT_READY: &str =
    "ReviewQ did not become ready in 15 seconds. Run `reviewq logs` to see why.";
/// The start door's socket unit. Each connection to it starts one `reviewq start-door`.
pub(crate) const START_SOCKET: &str = "reviewq-start.socket";
/// Every running start door connection.
pub(crate) const START_DOOR_INSTANCES: &str = "reviewq-start@*.service";
/// The transient service the dashboard's uninstall runs in, outside `reviewq.service`.
pub(crate) const UNINSTALL_JOB: &str = "reviewq-uninstall";

pub(crate) enum StartupCheck {
    Identity,
    Recovered,
    Operational,
}

/// Whether `reviewq.service` starts at login, and whether it is running now.
pub(crate) async fn state() -> Result<(bool, bool), Failure> {
    Ok(systemd::unit_state(UNIT).await?)
}

pub(crate) async fn switch(verb: &str) -> Result<(), Failure> {
    Ok(systemd::control(verb, UNIT).await?)
}

pub(crate) async fn ready(
    paths: &Folders,
    digest: &str,
    check: StartupCheck,
) -> Result<ServiceIdentity, Failure> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let executable = paths.data_dir.join("current/bin/reviewq").canonicalize()?;
    let client = client::client()?;
    loop {
        let (found, pid) =
            systemd::systemctl(&["show", UNIT, "--property=MainPID", "--value"], true).await?;
        if found
            && let Ok(pid) = pid.parse::<u32>()
            && pid != 0
            && std::fs::read_link(format!("/proc/{pid}/exe"))
                .is_ok_and(|running| running == executable)
            && let Ok(endpoint) =
                read_endpoint_with_build::<ControlEndpoint>(&paths.data_dir, digest)
        {
            let status = client::signed_once(
                &client,
                &endpoint,
                STATUS.method,
                STATUS.path,
                b"",
                STATUS.reply_limit,
            );
            match tokio::time::timeout_at(deadline, status).await {
                Ok(Ok(bytes)) => {
                    let ready = client::verify_service(&endpoint, &bytes)?;
                    let identity = endpoint.identity().clone();
                    let confirmed = match check {
                        StartupCheck::Identity => true,
                        StartupCheck::Recovered => ready.recovery_complete,
                        StartupCheck::Operational => ready.ready,
                    };
                    if confirmed {
                        return Ok(identity);
                    }
                }
                // The service answered, and its answer does not change by waiting.
                Ok(Err(error)) if Refused::is_final(&error) => return Err(error),
                // No answer yet, an answer to send again, or another program's.
                Ok(Err(_)) | Err(_) => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(NOT_READY.into());
        }
        tokio::time::sleep(Duration::from_millis(125)).await;
    }
}

/// One signed read of the queue's part of the status from the service of the build `digest`,
/// so a build that cannot read the saved queue or open the saved source settings counts as a
/// start that failed, with the service's sentence. A refusal the service marks retryable is
/// sent again, within 15 seconds.
pub(crate) async fn readable(paths: &Folders, digest: &str) -> Result<(), Failure> {
    let endpoint = read_endpoint_with_build::<ControlEndpoint>(&paths.data_dir, digest)?;
    let client = client::client()?;
    let read = client::call(&client, &endpoint, STATUS_QUEUE);
    tokio::time::timeout(Duration::from_secs(15), read)
        .await
        .map_err(|_| NOT_READY)??;
    Ok(())
}

pub(crate) async fn operate(start: bool) -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    let _lock = paths.lock()?;
    let record = install::journal::active(&paths)?;
    systemd::manager_version().await?;
    unit::location(&paths).await?;
    if start {
        ensure_running(&paths, &record).await?;
        println!("ReviewQ is running.");
    } else {
        switch("stop").await?;
        println!("ReviewQ is stopped.");
    }
    Ok(())
}

pub(crate) async fn open(named: Option<std::path::PathBuf>, options: Open) -> Result<(), Failure> {
    let installed_lookup = named.is_none();
    let data_dir = install::folders::data_dir(named)?;
    if installed_lookup {
        let paths = Folders::resolve()?;
        if let Some(record) = install::journal::installed(&paths)? {
            let _lock = paths.lock()?;
            let current = install::journal::active(&paths)?;
            if current != record {
                return Err("The active installation changed. Retry opening ReviewQ.".into());
            }
            systemd::manager_version().await?;
            unit::location(&paths).await?;
            ensure_running(&paths, &current).await?;
        }
    }
    client::open(&data_dir, options).await
}

pub(crate) async fn logs() -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    install::journal::verify_unit(&paths)?;
    unit::location(&paths).await?;
    // The start door's connections are included, so a failed start from the stopped page shows.
    let text = systemd::journal(&[UNIT, "reviewq-start@*"], 100).await?;
    println!("{text}");
    Ok(())
}

pub(crate) async fn notify() -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    if let Some(release) = install::journal::installed(&paths)?
        && let Some(windows) = release.windows_sender()?
    {
        let identity = ready(&paths, &release.binary, StartupCheck::Operational).await?;
        let endpoint =
            read_endpoint_with_build::<ControlEndpoint>(&paths.data_dir, &identity.build_digest)?;
        match windows.test(endpoint.browser()).await {
            DesktopOutcome::Delivered(None) => {
                println!("The Windows desktop notification service accepted the test.");
                return Ok(());
            }
            DesktopOutcome::Delivered(Some(_))
            | DesktopOutcome::NotStarted("windows_notification_acknowledgement_unavailable") => {
                return Err("Windows could not confirm the desktop test notification.".into());
            }
            DesktopOutcome::NotStarted(_) => {
                return Err("The Windows desktop notification service is unavailable.".into());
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

async fn ensure_running(
    paths: &Folders,
    record: &install::journal::Release,
) -> Result<(), Failure> {
    runtime_settings::Settings::load(&paths.data_dir, false)?;
    if let Err(error) = install::start_socket::repair(paths).await {
        eprintln!(
            "ReviewQ's Start button may not work. {}",
            with_full_stop(&error.to_string())
        );
    }
    if !state().await?.1 {
        // The user manager logs why a start failed, and `reviewq logs` shows it.
        switch("start")
            .await
            .map_err(|_| "ReviewQ did not start. Run `reviewq logs` to see why.")?;
    }
    ready(paths, &record.binary, StartupCheck::Operational).await?;
    Ok(())
}
