use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_utils::fs::AbsolutePath;

use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::settings::workspace::WorkspaceScope;

/// A skill an agent offers in a checkout: its name and the file that defines it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeSkill {
    pub name: String,
    pub path: AbsolutePath,
}

pub struct NativeSkillOption {
    pub skill: NativeSkill,
    pub description: Option<String>,
}

impl NativeSkillOption {
    pub fn new(skill: NativeSkill, description: Option<String>) -> Self {
        Self {
            skill,
            description: description.filter(|text| {
                !text.trim().is_empty()
                    && text.len() <= 2048
                    && !text.chars().any(|character| {
                        character.is_control() && !matches!(character, '\n' | '\r' | '\t')
                    })
            }),
        }
    }
}

pub trait NativeSkillReader: Send + Sync {
    fn skills(
        &self,
        checkout: AbsolutePath,
    ) -> BoxFuture<'_, Result<Vec<NativeSkillOption>, Error>>;
}

#[derive(Default)]
pub struct NativeSkills {
    pub codex: Option<Arc<dyn NativeSkillReader>>,
    pub claude: Option<Arc<dyn NativeSkillReader>>,
}

impl NativeSkills {
    /// The skill reader of `provider`: `PreconditionFailed` when this installation has none
    /// set up, which no retry changes.
    pub fn reader(&self, provider: HostProvider) -> Result<&dyn NativeSkillReader, Error> {
        match provider {
            HostProvider::Codex => self.codex.as_deref(),
            HostProvider::Claude => self.claude.as_deref(),
        }
        .ok_or(Error::PreconditionFailed)
    }

    pub async fn verify(&self, scope: &WorkspaceScope) -> Result<(), Error> {
        for repository in &scope.repositories {
            for (provider, skill) in [
                (
                    HostProvider::Codex,
                    repository.default_skills.codex.as_ref(),
                ),
                (
                    HostProvider::Claude,
                    repository.default_skills.claude.as_ref(),
                ),
            ] {
                if let Some(skill) = skill {
                    let checkout = repository.checkout.as_ref().ok_or(Error::InvalidRequest)?;
                    let skills = self.reader(provider)?.skills(checkout.root.clone()).await?;
                    if !skills.iter().any(|option| &option.skill == skill) {
                        return Err(Error::NotFound);
                    }
                }
            }
        }
        Ok(())
    }
}
