use std::os::unix::ffi::OsStrExt;
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::launch::{
    Invocation, LaunchCheck, LaunchCheckResult, LaunchInput, LaunchLocator, LaunchOutcome,
    LaunchProgress,
};
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::provider::{AgentLauncher, Model, SessionProof, SkillOption};
use reviewq_core::settings::read_checkout;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_utils::fs::AbsolutePath;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use super::Cli;
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::jobs::claude_launch_job;
use crate::providers::claude::transcript::locate::verified_claude_source;
use crate::providers::claude::validate_id;

const ACK_LIMIT: u64 = 32 * 1024;
/// The first word of the line Claude Code prints when it starts a background job.
const BACKGROUNDED: &str = "backgrounded";

/// Claude Code's launch locator as it is saved: the home folder's path bytes, the job's name,
/// and the job the CLI acknowledged, once it did.
#[derive(Deserialize, Serialize)]
struct SavedLocator {
    agent_home: Vec<u8>,
    name: String,
    job: Option<String>,
}

/// Where a launched job is looked for: the saved locator, with the attempt's checkout and the
/// session seen running it.
struct JobLocator {
    home: AbsolutePath,
    checkout: AbsolutePath,
    name: Option<String>,
    agent_id: Option<AgentSessionId>,
    job: Option<String>,
}

impl JobLocator {
    /// The locator of the attempt `check` names: its saved name beside the attempt's columns.
    /// `None` without a home folder or checkout, as no job can be told apart then.
    fn of(check: LaunchCheck) -> Result<Option<Self>, Error> {
        let (Some(home), Some(checkout)) = (check.agent_home, check.checkout) else {
            return Ok(None);
        };
        let name = check
            .locator
            .map(|locator| serde_json::from_str::<SavedLocator>(&locator.0))
            .transpose()
            .map_err(|_| Error::Internal)?
            .map(|saved| saved.name);
        Ok(Some(Self {
            home,
            checkout,
            name,
            agent_id: check.agent_id,
            job: check.agent_job_id,
        }))
    }
}

impl AgentLauncher for Cli {
    fn models(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>, Error>> {
        self.list_models(checkout)
    }

    fn skills(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        self.list_skills(checkout)
    }

    /// The skill's slash command, followed by the arguments when there are any.
    fn skill_prompt(&self, skill: &str, args: Option<&str>) -> String {
        match args {
            Some(args) => format!("/{skill} {args}"),
            None => format!("/{skill}"),
        }
    }

    fn launch(&self, input: LaunchInput, progress: LaunchProgress) -> BoxFuture<'_, LaunchOutcome> {
        Box::pin(async move {
            // Nothing is started before the spawn: a busy ReviewQ leaves the launch to be
            // started again, and any other refusal ends it.
            let unstarted = |error| match error {
                Error::Busy => LaunchOutcome::NotStarted,
                _ => LaunchOutcome::Rejected,
            };
            if let Err(error) = self.launch_ready(&input, &progress).await {
                return unstarted(error);
            }
            let cwd = input.checkout.root.as_path();
            let mut command = self.command(cwd);
            let name = format!(
                "ReviewQ · !{} · {}",
                input.source.identity.iid(),
                progress.id()
            );
            command.args(["--bg", "--name", &name]).stdin(Stdio::null());
            if let Some(model) = &input.model {
                command.args(["--model", model]);
            }
            if let Some(effort) = &input.effort {
                command.args(["--effort", effort]);
            }
            command.arg("--").arg(input.prompt(self));

            // The locator is the last thing saved before the spawn, and only for a pending
            // attempt that is still current when it is written, so an attempt without one
            // never started a job, and the spawn follows a check made just before it.
            let saved = match self.saved_locator(&name, None) {
                Ok(saved) => saved,
                Err(error) => return unstarted(error),
            };
            if let Err(error) = progress.record_locator(saved).await {
                return unstarted(error);
            }
            let Ok(mut child) = command.spawn() else {
                return LaunchOutcome::Rejected;
            };
            // `claude --bg` must acknowledge its job within ten seconds, a bound that dozens of
            // processes starting together on one machine could break, so a Claude Code launch
            // takes a slot of the launch queue like any other.
            let acknowledgement = if let Some(out) = child.stdout.take() {
                tokio::time::timeout(Duration::from_secs(10), async {
                    let mut bytes = Vec::new();
                    out.take(ACK_LIMIT + 1).read_to_end(&mut bytes).await.ok()?;
                    if bytes.len() as u64 > ACK_LIMIT || !child.wait().await.ok()?.success() {
                        return None;
                    }
                    String::from_utf8(bytes).ok()
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            drop(child);
            let acknowledged = acknowledgement.as_deref().and_then(acknowledged_job);
            let locator = JobLocator {
                home: self.home.clone(),
                checkout: input.checkout.root,
                agent_id: None,
                name: Some(name.clone()),
                job: acknowledged.map(str::to_owned),
            };
            if let Some(job) = acknowledged {
                let Ok(saved) = self.saved_locator(&name, Some(job)) else {
                    return LaunchOutcome::Uncertain;
                };
                if progress.record_locator(saved).await.is_err() {
                    return LaunchOutcome::Uncertain;
                }
            }
            let mut observed_job = None;
            for delay in [0, 150, 300, 600] {
                if delay != 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                match self
                    .observe_launch_job(&locator, progress.created_at_ms())
                    .await
                {
                    Ok(Some(found)) => {
                        observed_job = Some(found);
                        break;
                    }
                    Err(Error::Conflict) => return LaunchOutcome::Uncertain,
                    _ => {}
                }
            }
            let Some((proof, job)) = observed_job else {
                return LaunchOutcome::Uncertain;
            };
            if progress
                .record_session(proof.clone(), Some(job))
                .await
                .is_err()
            {
                return LaunchOutcome::Uncertain;
            }
            if progress.register(proof, None).await.is_ok() && acknowledged.is_some() {
                LaunchOutcome::Confirmed
            } else {
                LaunchOutcome::Uncertain
            }
        })
    }

    /// The job the attempt started, when Claude Code lists it; a check without a home folder
    /// cannot tell.
    fn check_launch(&self, check: LaunchCheck) -> BoxFuture<'_, Result<LaunchCheckResult, Error>> {
        Box::pin(async move {
            let created_at_ms = check.created_at_ms;
            let Some(locator) = JobLocator::of(check)? else {
                return Ok(LaunchCheckResult::Unknown);
            };
            Ok(
                match self.observe_launch_job(&locator, created_at_ms).await? {
                    Some((proof, job)) => LaunchCheckResult::JobFound {
                        proof: Box::new(proof),
                        job,
                    },
                    None => LaunchCheckResult::Unknown,
                },
            )
        })
    }
}

impl Cli {
    /// The locator saved before the spawn, without `job`, and again once the CLI acknowledged
    /// the job.
    fn saved_locator(&self, name: &str, job: Option<&str>) -> Result<LaunchLocator, Error> {
        serde_json::to_string(&SavedLocator {
            agent_home: self.home.as_path().as_os_str().as_bytes().to_vec(),
            name: name.to_owned(),
            job: job.map(str::to_owned),
        })
        .map(LaunchLocator)
        .map_err(|_| Error::Internal)
    }

    async fn observe_launch_job(
        &self,
        locator: &JobLocator,
        attempt_started_at_ms: i64,
    ) -> Result<Option<(SessionProof, String)>, Error> {
        if locator.home != self.home {
            return Err(Error::Forbidden);
        }
        self.verify_checkout(&locator.checkout).await?;
        let cwd = locator.checkout.as_path();
        let Some(job) = claude_launch_job(
            self.command(cwd),
            cwd,
            locator.job.as_deref(),
            locator.agent_id.as_ref().map(|id| id.as_str()),
            locator.name.as_deref(),
        )
        .await?
        else {
            return Ok(None);
        };
        let job_started_at_ms = job.started_at.filter(|time| *time > 0);
        if locator.job.is_none()
            && locator.agent_id.is_none()
            && job_started_at_ms.is_none_or(|started| started < attempt_started_at_ms)
        {
            return Err(Error::Conflict);
        }
        let (Some(job_id), Some(session)) = (job.id, job.session_id) else {
            return Ok(None);
        };
        let session = session.parse().map_err(|_| Error::Conflict)?;
        validate_id(&session)?;
        let identity = AgentIdentity::new(DESCRIPTOR.provider_id()?, self.home.clone(), session);
        let binding = AgentBinding::new(identity, locator.checkout.clone());
        let probe = binding.clone();
        let source = tokio::task::spawn_blocking(move || {
            verified_claude_source(&probe, None, &std::sync::atomic::AtomicBool::new(false))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
        let name = job.name.as_deref().and_then(|name| {
            let display = if Some(name) == locator.name.as_deref() {
                name.rsplit_once(" · ").map_or(name, |(title, _)| title)
            } else {
                name
            };
            reviewq_core::providers::safe_label(display, 512).ok()
        });
        Ok(Some((
            SessionProof {
                binding,
                source,
                activity: None,
                metadata: reviewq_core::sessions::SessionMetadata {
                    name,
                    started_at_ms: job_started_at_ms,
                    ..Default::default()
                },
            },
            job_id,
        )))
    }

    async fn launch_ready(
        &self,
        input: &LaunchInput,
        progress: &LaunchProgress,
    ) -> Result<(), Error> {
        if !DESCRIPTOR.owns(&input.provider) {
            return Err(Error::InvalidRequest);
        }
        let (checkout, _) = read_checkout(&input.checkout.root).await?;
        if checkout != input.checkout {
            return Err(Error::StaleRevision);
        }
        if let Invocation::Skill { skill, .. } = &input.invocation
            && !self
                .list_skills(input.checkout.root.clone())
                .await?
                .iter()
                .any(|option| &option.skill == skill)
        {
            return Err(Error::StaleRevision);
        }
        if input.model.is_some() || input.effort.is_some() {
            let models = self.list_models(input.checkout.root.clone()).await?;
            let current = models
                .iter()
                .find(|model| {
                    input
                        .model
                        .as_ref()
                        .map_or(model.is_default, |value| value == &model.id)
                })
                .ok_or(Error::StaleRevision)?;
            if input
                .effort
                .as_ref()
                .is_some_and(|value| !current.efforts.contains(value))
            {
                return Err(Error::StaleRevision);
            }
        }
        progress.check().await
    }
}

fn acknowledged_job(output: &str) -> Option<&str> {
    let mut header = output.lines().next()?.split_whitespace();
    if header.next()? != BACKGROUNDED || header.next()? != "·" {
        return None;
    }
    let job = header.next()?;
    (job.len() <= 64 && job.bytes().all(|byte| byte.is_ascii_alphanumeric())).then_some(job)
}
