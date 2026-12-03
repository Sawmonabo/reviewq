//! A repository's default skills: the skills an agent offers in a checkout the settings page
//! drafts, and the check that each saved skill exists in its checkout.

use reviewq_protocol::api::settings::{self as dto, ConnectionKind};
use reviewq_protocol::ids::ProviderId;
use reviewq_utils::fs::AbsolutePath;

use super::Settings;
use super::active::{provider_ids, verify_draft_checkout};
use super::connections::{draft, verify_connection};
use super::fields;
use super::workspace::{self, WorkspaceScope};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::provider::AgentProvider;
use crate::providers::agents::registry::AgentRegistry;
use crate::providers::git_hosting::provider::GitHostingIdKind;

/// The most skills one agent may offer in a checkout the settings page drafts.
const MAX_CHECKOUT_SKILLS: usize = 256;

/// A skill an agent offers in a checkout: its name and the file that defines it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Skill {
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
        let registries = self.core.providers()?;
        registries.agents().get(&request.agent)?;
        let (kind, connection) = fields::connection(
            registries,
            request.connection.provider,
            request.connection.values,
        )?;
        if kind != ConnectionKind::GitHosting {
            return Err(Error::InvalidRequest);
        }
        provider_ids(self.core)?
            .exact_hosting(GitHostingIdKind::Project, request.project_id.as_str())?;
        let expected = request.expected_revision;
        let agent = with_program(registries.agents(), &request.agent)?;
        let checkout = workspace::path(request.checkout)?;
        let project = request.project_id.clone();
        let saved = self.read_credentials(actor.clone()).await?;
        let input = draft(connection, request.token)?;
        let hosting = verify_connection(self.core, &saved.value, expected, input).await?;
        self.revision_snapshot(actor.clone(), expected).await?;
        let verified = verify_draft_checkout(self.core, &hosting, project, checkout).await?;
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
                provider: request.agent,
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
/// are checked in order, and each repository's agents in the registry's order, not the map's.
pub(super) async fn verify_skills(
    agents: &AgentRegistry,
    scope: &WorkspaceScope,
) -> Result<(), Error> {
    for repository in &scope.repositories {
        for agent in agents.iter() {
            if let Some(skill) = repository.default_skills.get(&agent.id) {
                let checkout = repository.checkout.as_ref().ok_or(Error::InvalidRequest)?;
                let offered = with_program(agents, &agent.id)?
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
fn with_program<'a>(
    agents: &'a AgentRegistry,
    provider: &ProviderId,
) -> Result<&'a dyn AgentProvider, Error> {
    let agent = agents.get(provider)?.provider.as_ref();
    if !agent.has_program() {
        return Err(Error::PreconditionFailed);
    }
    Ok(agent)
}
