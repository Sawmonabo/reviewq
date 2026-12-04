//! Preparing a launch: reading the review, its MR, its checkout and its host's catalogue as
//! they are now, and checking a selection against them. A launch in line prepares itself each
//! time it tries, and a failure there names the step's part, which a launch that waits it out
//! tells as its cause.

use std::sync::Arc;

use reviewq_protocol::api::launch as dto;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_utils::fs::AbsolutePath;

use super::queue::{Blocked, WaitCause};
use super::receipts::{path, project_invocation};
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::events::Snapshot;
use crate::providers::agents::provider::{AgentLauncher, Model, SkillOption};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::reports::reminder::Rules;
use crate::settings::Skill;
use crate::settings::workspace::CheckoutBinding;
use crate::{Core, Error};

#[derive(Clone)]
pub struct LaunchSelection {
    pub invocation: Option<InvocationDraft>,
    pub context: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone)]
pub enum InvocationDraft {
    Skill {
        name: String,
        path: Option<AbsolutePath>,
        args: Option<String>,
    },
    Custom {
        prompt: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invocation {
    Skill { skill: Skill, args: Option<String> },
    Custom { prompt: String },
}

#[derive(Clone)]
pub struct LaunchInput {
    pub review: ReviewId,
    pub prior_source: ReviewSource,
    pub source: ReviewSource,
    pub settings: Revision,
    pub provider: ProviderId,
    pub checkout: CheckoutBinding,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub invocation: Invocation,
    pub context: Option<String>,
    /// ReviewQ's rule for filing, which ends the prompt.
    pub rules: Arc<Rules>,
}

impl LaunchInput {
    /// The text the lead receives: the invocation, a skill's in the words of `launcher`, the
    /// agent's, the user's context, the MR to review and, last, ReviewQ's rule for filing.
    pub fn prompt(&self, launcher: &dyn AgentLauncher) -> String {
        let mut text = match &self.invocation {
            Invocation::Custom { prompt } => prompt.clone(),
            Invocation::Skill { skill, args } => {
                launcher.skill_prompt(&skill.name, args.as_deref())
            }
        };
        if let Some(context) = &self.context {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(context);
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "Review {}!{} at {}.",
            self.source.project_path,
            self.source.identity.iid(),
            self.source.head_sha,
        ));
        self.rules.append(&mut text);
        text
    }
}

pub struct LaunchPreparation {
    pub review: ReviewId,
    pub prior_source: ReviewSource,
    pub source: ReviewSource,
    pub settings: Revision,
    pub provider: ProviderId,
    pub checkout: CheckoutBinding,
    pub default_skill: Option<Skill>,
    pub models: Vec<Model>,
    pub skills: Vec<SkillOption>,
    pub rules: Arc<Rules>,
}

impl LaunchPreparation {
    pub fn select(self, selection: LaunchSelection) -> Result<LaunchInput, Error> {
        if self.source.state != MergeRequestState::Open {
            return Err(Error::Conflict);
        }
        validate_text(selection.context.as_deref(), 16 * 1024, true)?;
        validate_text(selection.model.as_deref(), 256, false)?;
        validate_text(selection.effort.as_deref(), 64, false)?;
        select_model(
            &self.models,
            selection.model.as_deref(),
            selection.effort.as_deref(),
        )?;
        let invocation = match selection.invocation {
            Some(InvocationDraft::Custom { prompt }) => {
                validate_text(Some(&prompt), 48 * 1024, true)?;
                Invocation::Custom { prompt }
            }
            Some(InvocationDraft::Skill { name, path, args }) => {
                validate_text(Some(&name), 256, false)?;
                validate_text(args.as_deref(), 16 * 1024, true)?;
                let mut available = self.skills.iter().map(|option| &option.skill).filter(|skill| {
                    skill.name == name && path.as_ref().is_none_or(|path| *path == skill.path)
                });
                let skill = available.next().ok_or(Error::NotFound)?.clone();
                if available.next().is_some() {
                    return Err(Error::Conflict);
                }
                Invocation::Skill { skill, args }
            }
            None => match self.default_skill {
                Some(skill) if self.skills.iter().any(|option| option.skill == skill) => Invocation::Skill { skill, args: None },
                Some(_) => return Err(Error::StaleRevision),
                None => Invocation::Custom { prompt: "Review the selected merge request and explain the evidence for your findings.".into() },
            },
        };
        Ok(LaunchInput {
            review: self.review,
            prior_source: self.prior_source,
            source: self.source,
            settings: self.settings,
            provider: self.provider,
            checkout: self.checkout,
            model: selection.model,
            effort: selection.effort,
            invocation,
            context: selection.context,
            rules: self.rules,
        })
    }
}

/// The step a failure came from, as the part it waits on.
trait On<T> {
    fn on(self, cause: WaitCause) -> Result<T, Blocked>;
}

impl<T> On<T> for Result<T, Error> {
    fn on(self, on: WaitCause) -> Result<T, Blocked> {
        self.map_err(|error| Blocked { error, on })
    }
}

/// What preparing a launch reads, held apart from the service so a launch that waits for a
/// slot in a task of its own prepares itself there.
pub(super) struct Preparer {
    core: Core,
}

impl Preparer {
    pub(super) fn new(core: &Core) -> Self {
        Self { core: core.clone() }
    }

    /// Reads what the launch of `review` on `provider` needs. With no Git host token saved it
    /// is `NotConnected`, and with an agent without its program `PreconditionFailed`, which
    /// no wait changes.
    pub(super) async fn load(
        &self,
        actor: Actor,
        review: ReviewId,
        provider: ProviderId,
    ) -> Result<Snapshot<LaunchPreparation>, Blocked> {
        let host = WaitCause::Provider(provider.clone());
        let git_hosting = WaitCause::Provider(git_hosting(&self.core).on(host.clone())?);
        let active = self
            .core
            .settings()
            .connections()
            .await
            .on(WaitCause::ReviewQ)?;
        let reader = match active.reader {
            Some(reader) => reader.reviews,
            None => {
                let texts = crate::settings::git_hosting(&self.core)
                    .on(git_hosting.clone())?
                    .descriptor()
                    .texts;
                return Err(Error::Provider(
                    texts.problem(ProblemKind::NotConnected, None),
                ))
                .on(git_hosting);
            }
        };
        let stored = self
            .core
            .queue()
            .overview(actor.clone(), review.clone(), None, 1)
            .await
            .on(WaitCause::ReviewQ)?;
        if stored.value.settings_revision != active.revision {
            return Err(Error::StaleRevision).on(WaitCause::ReviewQ);
        }
        let prior_source = stored.value.item.source;
        let identity = prior_source.identity.clone();
        let repository = active
            .scope
            .repositories
            .iter()
            .find(|repo| repo.project == *identity.project_id())
            .ok_or(Error::NotFound)
            .on(WaitCause::ReviewQ)?;
        let checkout = repository
            .checkout
            .clone()
            .ok_or(Error::PreconditionFailed)
            .on(WaitCause::ReviewQ)?;
        let project = ConfiguredProject {
            origin: identity.origin().clone(),
            project_id: identity.project_id().clone(),
        };
        let agent = &self
            .core
            .providers()
            .on(host.clone())?
            .agents()
            .get(&provider)
            .on(host.clone())?
            .provider;
        if !agent.has_program() {
            return Err(Error::PreconditionFailed).on(host);
        }
        let launcher = agent.launcher();
        // The checkout is read with Git, ReviewQ's own work, and its remote checked against
        // the Git host.
        reader
            .verify_launch_checkout(project, checkout.clone())
            .await
            .map_err(|error| Blocked {
                on: match error {
                    Error::GitUnanswered => WaitCause::ReviewQ,
                    _ => git_hosting.clone(),
                },
                error,
            })?;
        let (source, models, skills) = tokio::try_join!(
            async {
                reader
                    .review(identity.clone())
                    .await
                    .and_then(|review| review.ok_or(Error::Unavailable))
                    .on(git_hosting.clone())
            },
            async {
                launcher
                    .models(checkout.root.clone())
                    .await
                    .on(host.clone())
            },
            async {
                launcher
                    .skills(checkout.root.clone())
                    .await
                    .on(host.clone())
            },
        )?;
        if source.identity != identity {
            return Err(Error::Conflict).on(git_hosting);
        }
        let current = self
            .core
            .queue()
            .overview(actor, review.clone(), None, 1)
            .await
            .on(WaitCause::ReviewQ)?;
        if current.value.settings_revision != active.revision
            || current.value.item.source.identity != identity
            || (current.value.item.source != prior_source && current.value.item.source != source)
        {
            return Err(Error::StaleRevision).on(WaitCause::ReviewQ);
        }
        let default_skill = repository.default_skills.get(&provider).cloned();
        let rules = Arc::clone(self.core.reports().rules().on(WaitCause::ReviewQ)?);
        Ok(Snapshot {
            cursor: current.cursor,
            value: LaunchPreparation {
                review,
                prior_source: current.value.item.source,
                source,
                settings: active.revision,
                provider,
                checkout,
                default_skill,
                models,
                skills,
                rules,
            },
        })
    }
}

/// The ID of the Git hosting provider, as its registry holds it, which a launch that waits on
/// it names.
pub(super) fn git_hosting(core: &Core) -> Result<ProviderId, Error> {
    let provider = core
        .providers()?
        .git_hosting()
        .iter()
        .next()
        .ok_or(Error::Internal)?;
    ProviderId::new(provider.descriptor().id).map_err(|_| Error::Internal)
}

/// What the launch of `review` on `provider` needs, read now; a failure is its error alone.
pub(super) async fn load(
    core: &Core,
    actor: Actor,
    review: ReviewId,
    provider: ProviderId,
) -> Result<Snapshot<LaunchPreparation>, Error> {
    Preparer::new(core)
        .load(actor, review, provider)
        .await
        .map_err(|blocked| blocked.error)
}

pub fn selection(
    invocation: Option<dto::Invocation>,
    context: Option<String>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<LaunchSelection, Error> {
    let invocation = match invocation {
        Some(dto::Invocation::Custom { prompt }) => Some(InvocationDraft::Custom { prompt }),
        Some(dto::Invocation::Skill { name, path, args }) => Some(InvocationDraft::Skill {
            name,
            args,
            path: path
                .map(|value| {
                    if value.len() > 4096 || value.contains('\0') {
                        return Err(Error::InvalidRequest);
                    }
                    AbsolutePath::from_canonical(value.into()).map_err(|_| Error::InvalidRequest)
                })
                .transpose()?,
        }),
        None => None,
    };
    Ok(LaunchSelection {
        invocation,
        context,
        model,
        effort,
    })
}

pub(super) fn preview(
    input: LaunchInput,
    launcher: &dyn AgentLauncher,
) -> Result<dto::Preview, Error> {
    let prompt = input.prompt(launcher);
    let invocation = project_invocation(input.invocation)?;
    Ok(dto::Preview {
        review_id: input.review.clone(),
        provider: input.provider.clone(),
        settings_revision: input.settings,
        source_sha: input.source.head_sha.clone(),
        checkout: path(&input.checkout.root)?,
        invocation,
        context: input.context,
        model: input.model,
        effort: input.effort,
        prompt,
    })
}

fn select_model(
    models: &[Model],
    requested: Option<&str>,
    effort: Option<&str>,
) -> Result<(), Error> {
    let matches = |model: &&Model| requested.map_or(model.is_default, |id| model.id == id);
    if requested.is_none() && effort.is_none() {
        return Ok(());
    }
    let mut choices = models.iter().filter(matches);
    let model = choices.next().ok_or(Error::NotFound)?;
    if choices.next().is_some()
        || effort.is_some_and(|wanted| !model.efforts.iter().any(|advertised| advertised == wanted))
    {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

fn validate_text(text: Option<&str>, limit: usize, multiline: bool) -> Result<(), Error> {
    if text.is_some_and(|text| {
        text.trim().is_empty()
            || text.len() > limit
            || text
                .chars()
                .any(|ch| ch.is_control() && !(multiline && matches!(ch, '\n' | '\r' | '\t')))
    }) {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}
