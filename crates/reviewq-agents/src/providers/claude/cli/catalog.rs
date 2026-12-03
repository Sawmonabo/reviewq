use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_core::providers::agents::provider;
use reviewq_core::providers::agents::provider::SkillOption;
use reviewq_core::settings::Skill;
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::Cli;
use crate::providers::claude::descriptor::DESCRIPTOR;

/// A catalogue Claude Code answered that ReviewQ cannot read.
const UNREADABLE: Error = Error::Provider(ProviderProblem {
    provider: reviewq_protocol::ids::ProviderId::from_static(DESCRIPTOR.id),
    kind: ProblemKind::Unusable,
    message: Cow::Borrowed(DESCRIPTOR.texts.unusable),
    retry_after: None,
});

const MAX_CONTROL_BYTES: u64 = 1024 * 1024;
const MAX_CATALOGUE_ENTRIES: usize = 512;

#[derive(Deserialize)]
pub(super) struct Catalogue {
    pub(super) commands: Vec<CatalogueCommand>,
    pub(super) models: Vec<Model>,
}

#[derive(Deserialize)]
pub(super) struct CatalogueCommand {
    pub(super) name: String,
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) builtin: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Model {
    pub(super) value: String,
    pub(super) display_name: String,
    pub(super) supported_effort_levels: Option<Vec<Effort>>,
}

/// An effort level Claude Code reports for a model; a level ReviewQ does not know is left out.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    #[serde(other)]
    Other,
}

impl Effort {
    /// The level as Claude Code writes it; `None` for a level ReviewQ does not know.
    fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
            Self::Max => Some("max"),
            Self::Other => None,
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "type")]
    kind: FrameKind,
    response: Option<Control>,
}

/// The `type` of one stream-json frame; only a control response is read.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FrameKind {
    ControlResponse,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Control {
    subtype: String,
    request_id: String,
    response: Option<Catalogue>,
}

impl Cli {
    /// The models Claude Code offers in `checkout`.
    pub(super) fn list_models(
        &self,
        checkout: AbsolutePath,
    ) -> BoxFuture<'_, Result<Vec<provider::Model>, Error>> {
        Box::pin(async move {
            let catalogue = self.catalogue(checkout).await?;
            let mut models = Vec::new();
            let mut ids = BTreeSet::new();
            for model in &catalogue.models {
                if !valid_label(&model.value, 256)
                    || model.value.starts_with('-')
                    || !valid_label(&model.display_name, 256)
                    || !ids.insert(&model.value)
                {
                    return Err(UNREADABLE);
                }
                let efforts = model
                    .supported_effort_levels
                    .iter()
                    .flatten()
                    .filter_map(|level| level.as_str())
                    .map(str::to_owned)
                    .collect();
                models.push(provider::Model {
                    id: model.value.clone(),
                    label: model.display_name.clone(),
                    is_default: model.value == "default",
                    default_effort: None,
                    efforts,
                });
            }
            if models.is_empty() {
                return Err(UNREADABLE);
            }
            Ok(models)
        })
    }
}

impl Cli {
    /// The skills Claude Code offers in `checkout`, each with the file that defines it.
    pub(super) fn list_skills(
        &self,
        checkout: AbsolutePath,
    ) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        Box::pin(async move {
            let catalogue = self.catalogue(checkout.clone()).await?;
            let mut names = BTreeSet::new();
            let mut output = Vec::new();
            for item in &catalogue.commands {
                let name = item.name.trim_start_matches('/');
                if item.builtin || !valid_command(name) || !names.insert(name) {
                    continue;
                }
                if let Some(path) = skill_path(self, &checkout, name).await? {
                    output.push(SkillOption::new(
                        Skill {
                            name: name.to_owned(),
                            path,
                        },
                        item.description.clone(),
                    ));
                }
            }
            Ok(output)
        })
    }
}

pub(super) async fn read(cli: &Cli, checkout: &AbsolutePath) -> Result<Catalogue, Error> {
    let mut command = cli.command(checkout.as_path());
    command
        .args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources",
            "user,project,local",
        ])
        .stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|error| match error.kind() {
        // Missing or not allowed to run lasts; anything else, such as too many processes
        // for now, passes.
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => UNREADABLE,
        _ => Error::Unavailable,
    })?;
    let request_id = format!("reviewq-{}", uuid::Uuid::new_v4());
    let request = serde_json::json!({
        "type": "control_request", "request_id": request_id,
        "request": {"subtype": "initialize", "hooks": null},
    });
    let mut stdin = child.stdin.take().ok_or(Error::Unavailable)?;
    let stdout = child.stdout.take().ok_or(Error::Unavailable)?;
    let mut reader = BufReader::new(stdout.take(MAX_CONTROL_BYTES + 1));
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        stdin
            .write_all(request.to_string().as_bytes())
            .await
            .map_err(|_| Error::Unavailable)?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|_| Error::Unavailable)?;
        stdin.flush().await.map_err(|_| Error::Unavailable)?;
        read_response(&mut reader, &request_id).await
    })
    .await
    .map_err(|_| Error::Unavailable)?;
    // The catalogue connection has no user turn. Closing its private stdin lets it exit.
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
    result
}

async fn read_response(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    request: &str,
) -> Result<Catalogue, Error> {
    let mut consumed = 0_u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        let length = reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| Error::Unavailable)?;
        consumed += length as u64;
        if consumed > MAX_CONTROL_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        if length == 0 || !line.ends_with(b"\n") {
            return Err(Error::Unavailable);
        }
        // A reply ReviewQ cannot read reads the same when asked again.
        let frame: Envelope = serde_json::from_slice(&line).map_err(|_| UNREADABLE)?;
        if !matches!(frame.kind, FrameKind::ControlResponse) {
            continue;
        }
        let control = frame.response.ok_or(UNREADABLE)?;
        if control.request_id != request {
            continue;
        }
        if control.subtype != "success" {
            return Err(UNREADABLE);
        }
        let result = control.response.ok_or(UNREADABLE)?;
        if result.commands.len() > MAX_CATALOGUE_ENTRIES
            || result.models.len() > MAX_CATALOGUE_ENTRIES
        {
            return Err(Error::PayloadTooLarge);
        }
        return Ok(result);
    }
}

async fn skill_path(
    cli: &Cli,
    checkout: &AbsolutePath,
    name: &str,
) -> Result<Option<AbsolutePath>, Error> {
    let mut candidates = Vec::new();
    let checkout_root = checkout.as_path().join(".claude");
    for root in [&checkout_root, cli.home.as_path()] {
        conventional_paths(root, name, &mut candidates);
    }
    let mut matching = BTreeSet::new();
    for path in candidates {
        if let Ok(path) = tokio::fs::canonicalize(path).await
            && tokio::fs::metadata(&path)
                .await
                .is_ok_and(|metadata| metadata.is_file())
        {
            matching.insert(path);
        }
    }
    if matching.len() != 1 {
        return Ok(None);
    }
    matching
        .into_iter()
        .next()
        .map(AbsolutePath::from_canonical)
        .transpose()
        .map_err(|_| Error::Unavailable)
}

fn conventional_paths(root: &Path, name: &str, output: &mut Vec<PathBuf>) {
    if !name.contains(':') {
        output.push(root.join("skills").join(name).join("SKILL.md"));
    }
    let command = name
        .split(':')
        .fold(root.join("commands"), |path, part| path.join(part));
    output.push(command.with_extension("md"));
}

fn valid_command(value: &str) -> bool {
    value.len() <= 256
        && value.split(':').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
}

fn valid_label(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
