//! Preparing a launch: reading the review, its MR, its checkout and its host's catalogue as
//! they are now. A launch in line prepares itself each time it tries, and a failure there
//! names the step's part, which a launch that waits it out tells as its cause.

use std::sync::Arc;

use reviewq_core::access::GITLAB;
use reviewq_core::actor::Actor;
use reviewq_core::error::ProblemKind;
use reviewq_core::events::Snapshot;
use reviewq_core::launch::{self as app, Blocked, Cause, NativeModels};
use reviewq_core::providers::git_hosting::reviews::ConfiguredProject;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::settings::NativeSkills;
use reviewq_core::{Core, Error};
use reviewq_protocol::ids::ReviewId;

use crate::entry::Entry;

pub(in crate::entry) async fn load(
    entry: &Entry,
    actor: Actor,
    review: ReviewId,
    provider: HostProvider,
) -> Result<Snapshot<app::LaunchPreparation>, Error> {
    Preparer::new(entry)
        .load(actor, review, provider)
        .await
        .map_err(|blocked| blocked.error)
}

/// The step a failure came from, as the part it waits on.
trait On<T> {
    fn on(self, cause: Cause) -> Result<T, Blocked>;
}

impl<T> On<T> for Result<T, Error> {
    fn on(self, on: Cause) -> Result<T, Blocked> {
        self.map_err(|error| Blocked { error, on })
    }
}

/// What preparing a launch reads, held apart from the entry so a launch that waits for a slot
/// in a task of its own prepares itself there.
pub(super) struct Preparer {
    core: Core,
    source: Arc<reviewq_core::settings::State>,
    models: NativeModels,
    skills: NativeSkills,
}

impl Preparer {
    pub(super) fn new(entry: &Entry) -> Self {
        Self {
            core: entry.core.clone(),
            source: entry.source.clone(),
            models: NativeModels {
                codex: entry.models.codex.clone(),
                claude: entry.models.claude.clone(),
            },
            skills: NativeSkills {
                codex: entry.skills.codex.clone(),
                claude: entry.skills.claude.clone(),
            },
        }
    }

    /// Reads what the launch of `review` on `provider` needs. With no GitLab token saved it
    /// is `NotConnected`, which no wait changes.
    pub(super) async fn load(
        &self,
        actor: Actor,
        review: ReviewId,
        provider: HostProvider,
    ) -> Result<Snapshot<app::LaunchPreparation>, Blocked> {
        let host = Cause::Host(provider);
        let active = self.source.current().await.on(Cause::ReviewQ)?;
        let reader = active
            .reader
            .ok_or_else(|| Error::Provider(GITLAB.problem(ProblemKind::NotConnected, None)))
            .on(Cause::GitLab)?
            .reviews;
        let stored = self
            .core
            .queue()
            .read_review(actor.clone(), review.clone(), None, 1)
            .await
            .on(Cause::ReviewQ)?;
        if stored.value.settings_revision != active.revision {
            return Err(Error::StaleRevision).on(Cause::ReviewQ);
        }
        let prior_source = stored.value.item.source;
        let identity = prior_source.identity.clone();
        let repository = active
            .scope
            .repositories
            .iter()
            .find(|repo| repo.project == identity.project_id())
            .ok_or(Error::NotFound)
            .on(Cause::ReviewQ)?;
        let checkout = repository
            .checkout
            .clone()
            .ok_or(Error::PreconditionFailed)
            .on(Cause::ReviewQ)?;
        let project = ConfiguredProject {
            origin: identity.origin().clone(),
            project_id: identity.project_id(),
        };
        let models = self.models.reader(provider).on(host)?;
        let skills = self.skills.reader(provider).on(host)?;
        // The checkout is read with Git, ReviewQ's own work, and its remote checked against
        // GitLab.
        reader
            .verify_launch_checkout(project, checkout.clone())
            .await
            .map_err(|error| Blocked {
                on: match error {
                    Error::GitUnanswered => Cause::ReviewQ,
                    _ => Cause::GitLab,
                },
                error,
            })?;
        let (source, models, skills) = tokio::try_join!(
            async { reader.review(identity.clone()).await.on(Cause::GitLab) },
            async { models.models(checkout.root.clone()).await.on(host) },
            async { skills.skills(checkout.root.clone()).await.on(host) },
        )?;
        if source.identity != identity {
            return Err(Error::Conflict).on(Cause::GitLab);
        }
        let current = self
            .core
            .queue()
            .read_review(actor, review.clone(), None, 1)
            .await
            .on(Cause::ReviewQ)?;
        if current.value.settings_revision != active.revision
            || current.value.item.source.identity != identity
            || (current.value.item.source != prior_source && current.value.item.source != source)
        {
            return Err(Error::StaleRevision).on(Cause::ReviewQ);
        }
        let default_skill = match provider {
            HostProvider::Codex => repository.default_skills.codex.clone(),
            HostProvider::Claude => repository.default_skills.claude.clone(),
        };
        Ok(Snapshot {
            cursor: current.cursor,
            value: app::LaunchPreparation {
                review,
                prior_source: current.value.item.source,
                source,
                settings: active.revision,
                provider,
                checkout,
                default_skill,
                models,
                skills,
            },
        })
    }
}
