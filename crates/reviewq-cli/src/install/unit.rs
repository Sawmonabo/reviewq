//! `reviewq.service`: the user unit rendered from a release's template, the agents' settings and
//! ReviewQ's folders, and the checks that the user manager loads ReviewQ's units from the files
//! ReviewQ installs.

use std::path::Path;

use reviewq_core::providers::agents::installer::UnitSetting;
use reviewq_core::providers::agents::installer::files::refused;
use reviewq_platform::systemd;

use super::Failure;
use super::folders::Folders;
use crate::service::{START_SOCKET, UNIT};

/// The template's one line for the agents' settings.
const AGENTS: &str = "@agents@";
/// The oldest systemd that loads ReviewQ's units: the `:` their `ExecStart` begins with
/// arrived in 242, after every other setting they use.
const OLDEST_SYSTEMD: u32 = 242;
/// An instance of the start socket's per-connection template, named only to ask the user
/// manager which file the template loads from.
const START_SERVICE_INSTANCE: &str = "reviewq-start@check.service";

/// The service unit from `template`, with the agents' settings, in the list's order, one line
/// each in place of its `@agents@` line: `Environment=` with the value, or `UnsetEnvironment=`
/// when the agent has none.
pub(crate) fn render(
    paths: &Folders,
    template: &Path,
    agents: &[UnitSetting],
) -> Result<Vec<u8>, Failure> {
    let mut text = std::fs::read_to_string(template)?;
    replace_once(&mut text, "@executable@", &executable(paths)?)?;
    for (placeholder, key, value) in [
        ("@home@", "HOME=", paths.home.clone()),
        (
            "@data@",
            "XDG_DATA_HOME=",
            paths
                .data_dir
                .parent()
                .ok_or("Missing data root.")?
                .to_path_buf(),
        ),
        ("@config@", "XDG_CONFIG_HOME=", paths.config_home.clone()),
        ("@state@", "XDG_STATE_HOME=", paths.state_home.clone()),
    ] {
        replace_once(&mut text, placeholder, &unit_arg(key, &value)?)?;
    }
    let lines = agents
        .iter()
        .map(|setting| match &setting.value {
            Some(path) => Ok(format!(
                "Environment={}",
                unit_arg(&format!("{}=", setting.key), path)?
            )),
            None => Ok(format!("UnsetEnvironment={}", setting.key)),
        })
        .collect::<Result<Vec<_>, Failure>>()?;
    replace_once(&mut text, AGENTS, &lines.join("\n"))?;
    Ok(text.into_bytes())
}

/// Whether `unit` names a home in the agent's variable `key`: no line unsets it.
pub(crate) fn names(unit: &[u8], key: &str) -> bool {
    let unset = format!("UnsetEnvironment={key}");
    !unit
        .split(|byte| *byte == b'\n')
        .any(|line| line == unset.as_bytes())
}

/// The installed launcher's executable as a quoted unit argument, for every `ExecStart`.
pub(crate) fn executable(paths: &Folders) -> Result<String, Failure> {
    unit_arg("", &paths.data_dir.join("current/bin/reviewq"))
}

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

/// Fails when the user manager loads ReviewQ's service, start socket or start socket template
/// from a file other than the one ReviewQ installs. An instance reports its template's file.
pub(crate) async fn location(paths: &Folders) -> Result<(), Failure> {
    for (unit, path) in [
        (UNIT, &paths.unit),
        (START_SOCKET, &paths.start_socket),
        (START_SERVICE_INSTANCE, &paths.start_service),
    ] {
        if let Some(location) = systemd::fragment_path(unit).await?
            && location != *path
        {
            return Err(refused(format!(
                "Preserved the unrelated unit at {}.",
                location.display()
            )));
        }
    }
    Ok(())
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
