use std::sync::Arc;

use reviewq_utils::fs::AbsolutePath;

use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::AgentLauncher;
use crate::settings::workspace::WorkspaceScope;

/// A skill an agent offers in a checkout: its name and the file that defines it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeSkill {
    pub name: String,
    pub path: AbsolutePath,
}

#[derive(Default)]
pub struct NativeSkills {
    pub codex: Option<Arc<dyn AgentLauncher>>,
    pub claude: Option<Arc<dyn AgentLauncher>>,
}

impl NativeSkills {
    /// The skill reader of `provider`: `PreconditionFailed` when this installation has none
    /// set up, which no retry changes.
    pub fn reader(&self, provider: HostProvider) -> Result<&dyn AgentLauncher, Error> {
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
