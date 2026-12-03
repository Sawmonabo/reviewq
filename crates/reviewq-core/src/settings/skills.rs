//! A repository's default skills: the skills an agent offers in a checkout the settings page
//! drafts, and the check that each saved skill exists in its checkout.

use reviewq_protocol::api::sessions::HostProviderDto;
use reviewq_protocol::api::settings as dto;
use reviewq_utils::fs::AbsolutePath;

use super::Settings;
use super::active::{provider_ids, verify_draft_checkout};
use super::connections::{draft, verify_connection};
use super::workspace::{self, WorkspaceScope};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::provider::AgentProvider;
use crate::providers::agents::registry::AgentRegistry;
use crate::providers::git_hosting::provider::GitHostingIdKind;
use crate::sessions::identity::HostProvider;

/// The most skills one agent may offer in a checkout the settings page drafts.
const MAX_CHECKOUT_SKILLS: usize = 256;

/// A skill an agent offers in a checkout: its name and the file that defines it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeSkill {
    pub name: String,
    pub path: AbsolutePath,
}

impl Settings<'_> {
    /// The skills an agent offers in a drafted checkout, after the drafted Git hosting
    /// connection and the checkout are verified, under the cursor of the settings they were
    /// checked against.
    pub async fn checkout_skills(
        &self,
        actor: Actor,
        request: dto::CheckoutSkillsRequest,
    ) -> Result<Snapshot<dto::CheckoutSkills>, Error> {
        provider_ids(self.core)?
            .exact_hosting(GitHostingIdKind::Project, request.project_id.as_str())?;
        let expected = request.expected_revision;
        let provider = match request.provider {
            HostProviderDto::Codex => HostProvider::Codex,
            HostProviderDto::Claude => HostProvider::Claude,
        };
        let agent = with_program(self.core.providers()?.agents(), provider)?;
        let checkout = workspace::path(request.checkout)?;
        let project = request.project_id.clone();
        let saved = self.read_credentials(actor.clone()).await?;
        let input = draft(
            dto::Provider::Gitlab,
            dto::ConnectionDraft::Gitlab(request.gitlab),
            request.token,
        )?;
        let gitlab = verify_connection(self.core, &saved.value, expected, input).await?;
        self.revision_snapshot(actor.clone(), expected).await?;
        let verified = verify_draft_checkout(self.core, &gitlab, project, checkout).await?;
        let offered = agent.launcher().skills(verified.root.clone()).await?;
        if offered.len() > MAX_CHECKOUT_SKILLS {
            return Err(Error::PayloadTooLarge);
        }
        let current = self.revision_snapshot(actor, expected).await?;
        Ok(Snapshot {
            value: dto::CheckoutSkills {
                settings_revision: request.expected_revision,
                project_id: request.project_id,
                checkout: workspace::path_text(&verified.root)?,
                provider: request.provider,
                skills: offered
                    .into_iter()
                    .map(|option| workspace::skill(option.skill))
                    .collect::<Result<_, _>>()?,
            },
            cursor: current.cursor,
        })
    }
}

/// Refuses a workspace whose default skill is not offered in its repository's checkout:
/// `InvalidRequest` when the repository has no checkout, `PreconditionFailed` when its agent
/// lacks its program, `NotFound` when the agent does not offer the skill there. Repositories
/// are checked in order, Codex before Claude.
pub(super) async fn verify_skills(
    agents: &AgentRegistry,
    scope: &WorkspaceScope,
) -> Result<(), Error> {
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
                let offered = with_program(agents, provider)?
                    .launcher()
                    .skills(checkout.root.clone())
                    .await?;
                if !offered.iter().any(|option| &option.skill == skill) {
                    return Err(Error::NotFound);
                }
            }
        }
    }
    Ok(())
}

/// The registered agent `provider`: `PreconditionFailed` when it lacks its program, so it
/// offers no skills, which no retry changes.
fn with_program(
    agents: &AgentRegistry,
    provider: HostProvider,
) -> Result<&dyn AgentProvider, Error> {
    let agent = agents.get(provider)?.provider.as_ref();
    if !agent.has_program() {
        return Err(Error::PreconditionFailed);
    }
    Ok(agent)
}
