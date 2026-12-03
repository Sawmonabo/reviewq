use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reviewq_agents::AGENT_PROVIDERS;
use reviewq_platform::folders;
use serde::de::{Error as _, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::Error;
use crate::endpoint::default_data_dir;

/// The port both listeners use when `runtime.json` names none.
const DEFAULT_PORT: u16 = 8766;
/// The port a validation run uses when its `runtime.json` names none.
const VALIDATION_PORT: u16 = 8768;
const MAX_BYTES: u64 = 8192;
/// The start door listens this far above the browser port.
const START_PORT_OFFSET: u16 = 4;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub port: u16,
    pub poll_seconds: u64,
    pub desktop_notifications: bool,
    pub chromium_command: Option<String>,
    pub wsl_distribution: Option<String>,
    /// Each agent's program, by the setting's key in `runtime.json`.
    #[serde(skip)]
    agent_commands: BTreeMap<&'static str, String>,
}

impl Settings {
    /// Loads one private, non-secret startup snapshot before binding or opening SQLite.
    pub fn load(data_dir: &Path, validation: bool) -> Result<Self, Error> {
        let path = config_path(data_dir, validation);
        let invalid = |detail: &str| -> Error {
            format!("Invalid runtime settings at {} ({detail}).", path.display()).into()
        };
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    port: if validation {
                        VALIDATION_PORT
                    } else {
                        DEFAULT_PORT
                    },
                    ..Self::default()
                });
            }
            Err(_) => return Err(invalid("cannot open private file")),
        };
        let owner = rustix::process::getuid().as_raw();
        let metadata = file
            .metadata()
            .map_err(|_| invalid("cannot inspect file"))?;
        if !metadata.is_file()
            || metadata.uid() != owner
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(invalid("expected an owner-only regular file"));
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid("cannot read file"))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid("file exceeds 8 KiB"));
        }
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&bytes).map_err(|_| invalid("expected a JSON object"))?;
        for (key, value) in &fields {
            let valid = match key.as_str() {
                "port" => value
                    .as_u64()
                    .is_some_and(|value| (1024..=65531).contains(&value)),
                "pollSeconds" => value.as_u64().is_some_and(|value| {
                    value >= 60
                        && tokio::time::Instant::now()
                            .checked_add(Duration::from_secs(value))
                            .is_some()
                }),
                "desktopNotifications" => value.is_boolean(),
                "wslDistribution" => value.as_str().is_some_and(|value| {
                    value.len() <= 256
                        && !value.starts_with('-')
                        && !value.chars().any(char::is_control)
                }),
                "chromiumCommand" => value.as_str().is_some_and(valid_command),
                key if agent_command_key(key).is_some() => {
                    value.as_str().is_some_and(valid_command)
                }
                _ => return Err(invalid("unexpected property")),
            };
            if !valid {
                return Err(invalid(key));
            }
        }
        let mut settings: Self = serde_json::from_slice::<OnceEach>(&bytes)
            .and_then(|_| serde_json::from_slice(&bytes))
            .map_err(|_| invalid("duplicate or unsupported property"))?;
        settings.agent_commands = fields
            .iter()
            .filter_map(|(key, value)| Some((agent_command_key(key)?, value.as_str()?.to_owned())))
            .collect();
        if validation && !fields.contains_key("port") {
            settings.port = VALIDATION_PORT;
        }
        Ok(settings)
    }

    /// The port both loopback listeners use: `explicit`, a `serve --port` override, or the
    /// saved one. 0 lets the system choose.
    pub fn port(&self, explicit: Option<u16>) -> Result<u16, Error> {
        let port = explicit.unwrap_or(self.port);
        if port != 0 && port < 1024 {
            return Err("The port must be 1024 or higher.".into());
        }
        Ok(port)
    }

    /// The program an agent's command setting names, by the setting's key in `runtime.json`.
    pub fn command(&self, key: &str) -> Option<&str> {
        self.agent_commands.get(key).map(String::as_str)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            poll_seconds: 300,
            desktop_notifications: true,
            chromium_command: None,
            wsl_distribution: None,
            agent_commands: BTreeMap::new(),
        }
    }
}

/// An object that names each property once; reading it into a map would let the last win.
struct OnceEach;

impl<'de> Deserialize<'de> for OnceEach {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(OnceEach)
    }
}

impl<'de> Visitor<'de> for OnceEach {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            map.next_value::<IgnoredAny>()?;
            if !seen.insert(key) {
                return Err(A::Error::custom("duplicate property"));
            }
        }
        Ok(self)
    }
}

pub fn config_path(data_dir: &Path, validation: bool) -> PathBuf {
    if validation || default_data_dir().as_deref() != Some(data_dir) {
        return data_dir.join("runtime.json");
    }
    folders::config_home()
        .map(|root| root.join("reviewq/runtime.json"))
        .unwrap_or_else(|| data_dir.join("runtime.json"))
}

/// The installed service's start door: the loopback port a Start click connects to while
/// ReviewQ is stopped. It is always the browser port plus four, so the stopped page works it
/// out from its own address. `None` when the browser port leaves no room for it.
pub fn start_port(browser: u16) -> Option<u16> {
    browser.checked_add(START_PORT_OFFSET)
}

/// The browser port whose start door is `start`, the inverse of [`start_port`].
pub fn browser_port(start: u16) -> Option<u16> {
    start.checked_sub(START_PORT_OFFSET)
}

/// The agent's own key when `key` is the setting that names an agent's program.
fn agent_command_key(key: &str) -> Option<&'static str> {
    AGENT_PROVIDERS
        .iter()
        .map(|agent| agent.descriptor.command_config_key)
        .find(|known| *known == key)
}

fn valid_command(value: &str) -> bool {
    let path = Path::new(value);
    !value.is_empty()
        && value.len() <= 4096
        && !value.chars().any(char::is_control)
        && (path.is_absolute() || !value.contains('/'))
}
