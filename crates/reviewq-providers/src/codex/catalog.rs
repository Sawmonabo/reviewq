use std::collections::HashSet;
use std::path::PathBuf;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::provider;
use reviewq_core::providers::agents::provider::SkillOption;
use reviewq_core::settings::NativeSkill;
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::connection::IN_LINE;
use super::{Codex, UNUSABLE};

/// What Codex answers when its queue of incoming requests is full: a request to try later.
const OVERLOADED: i64 = -32001;

/// The passing failure an error reply of Codex's app server names, if it names one: busy when
/// its request queue is full, and unavailable while it drains to restart, which it marks with
/// the reason `serverShuttingDown`, or with only its message in earlier versions, as its own
/// TUI reads it.
pub(super) fn passing_error(frame: &Value) -> Option<Error> {
    let error = frame.get("error")?;
    if error.get("code").and_then(Value::as_i64) == Some(OVERLOADED) {
        return Some(Error::Busy);
    }
    let reason = error.pointer("/data/reason").and_then(Value::as_str);
    let message = error.get("message").and_then(Value::as_str);
    let draining = match reason {
        Some(reason) => reason == "serverShuttingDown",
        None => message == Some("Server is draining; retry after reconnecting"),
    };
    draining.then_some(Error::Unavailable)
}

const MAX_SKILLS: usize = 512;
const MODEL_PAGE: usize = 50;
const MAX_MODEL_PAGES: usize = 8;

#[derive(Deserialize)]
struct Catalog {
    data: Vec<CheckoutSkills>,
}

#[derive(Deserialize)]
struct CheckoutSkills {
    cwd: PathBuf,
    skills: Vec<Skill>,
}

#[derive(Deserialize)]
struct Skill {
    name: String,
    path: PathBuf,
    enabled: bool,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Models {
    data: Vec<Model>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    model: String,
    display_name: String,
    is_default: bool,
    hidden: bool,
    default_reasoning_effort: String,
    supported_reasoning_efforts: Vec<Effort>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Effort {
    reasoning_effort: String,
}

impl Codex {
    /// The models Codex offers, every page of them, without the hidden ones.
    pub(super) fn list_models(&self) -> BoxFuture<'_, Result<Vec<provider::Model>, Error>> {
        Box::pin(async move {
            let mut models = Vec::new();
            let mut seen = HashSet::new();
            let mut cursors = HashSet::new();
            let mut cursor = None;
            for _ in 0..MAX_MODEL_PAGES {
                let page: Models = self
                    .connection
                    .read_catalogue(
                        "model/list",
                        json!({"cursor":cursor,"limit":MODEL_PAGE,"includeHidden":false}),
                        Some(Instant::now() + IN_LINE),
                    )
                    .await?;
                if page.data.len() > MODEL_PAGE
                    || (page.next_cursor.is_some() && page.data.is_empty())
                {
                    return Err(UNUSABLE);
                }
                for row in page.data.into_iter().filter(|row| !row.hidden) {
                    if !visible(&row.model, 256)
                        || !visible(&row.display_name, 512)
                        || !seen.insert(row.model.clone())
                        || row.supported_reasoning_efforts.len() > 8
                    {
                        return Err(UNUSABLE);
                    }
                    let efforts: Vec<_> = row
                        .supported_reasoning_efforts
                        .into_iter()
                        .map(|effort| effort.reasoning_effort)
                        .collect();
                    if efforts.iter().any(|effort| !visible(effort, 64))
                        || !visible(&row.default_reasoning_effort, 64)
                    {
                        return Err(UNUSABLE);
                    }
                    models.push(provider::Model {
                        id: row.model,
                        label: row.display_name,
                        is_default: row.is_default,
                        default_effort: Some(row.default_reasoning_effort),
                        efforts,
                    });
                }
                let Some(next) = page.next_cursor else {
                    return Ok(models);
                };
                if !visible(&next, 4096) || !cursors.insert(next.clone()) {
                    return Err(Error::Conflict);
                }
                cursor = Some(next);
            }
            Err(Error::PayloadTooLarge)
        })
    }
}

fn visible(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

impl Codex {
    /// The enabled skills Codex lists for `checkout`.
    pub(super) fn list_skills(
        &self,
        checkout: AbsolutePath,
    ) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        Box::pin(async move {
            let reply: Catalog = self
                .connection
                .read_catalogue(
                    "skills/list",
                    json!({"cwds":[checkout.as_path()],"forceReload":true}),
                    Some(Instant::now() + IN_LINE),
                )
                .await?;
            let [selected] = reply.data.as_slice() else {
                return Err(UNUSABLE);
            };
            if selected.cwd != checkout.as_path() {
                return Err(Error::Conflict);
            }
            if selected.skills.len() > MAX_SKILLS {
                return Err(Error::PayloadTooLarge);
            }
            let mut seen = HashSet::new();
            let mut result = Vec::new();
            for skill in reply
                .data
                .into_iter()
                .flat_map(|entry| entry.skills)
                .filter(|skill| skill.enabled)
            {
                if skill.name.is_empty()
                    || skill.name.len() > 256
                    || skill.name.chars().any(char::is_control)
                    || skill
                        .path
                        .to_str()
                        .is_none_or(|path| path.len() > 4096 || path.contains('\0'))
                {
                    return Err(UNUSABLE);
                }
                let path = AbsolutePath::from_canonical(skill.path).map_err(|_| UNUSABLE)?;
                if seen.insert((skill.name.clone(), path.clone())) {
                    result.push(SkillOption::new(
                        NativeSkill {
                            name: skill.name,
                            path,
                        },
                        skill.description,
                    ));
                }
            }
            Ok(result)
        })
    }
}
