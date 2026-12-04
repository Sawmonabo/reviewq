use std::os::unix::ffi::OsStrExt;
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::launch::{
    Invocation, LaunchAsk, LaunchCheck, LaunchHandOver, LaunchInput, LaunchLocator, LaunchOutcome,
    LaunchProgress, LaunchRead,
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
use crate::providers::claude::jobs::{Job, LIST_LIMIT, WantedJob, claude_launch_jobs};
use crate::providers::claude::transcript::locate::verified_claude_source;
use crate::providers::claude::validate_id;

#[cfg(test)]
mod tests;

const ACK_LIMIT: u64 = 32 * 1024;
/// When a launcher still running is stopped.
const LAUNCHER_TIME: Duration = Duration::from_secs(10);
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
            // The launcher ends by its own exit, or is stopped at ten seconds, a bound that
            // dozens of processes starting together on one machine could break, so a Claude
            // Code launch takes a slot of the launch queue like any other. Its exit code proves
            // nothing; its first `ACK_LIMIT` bytes are kept for the acknowledgement.
            let mut acknowledgement = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = tokio::time::timeout(LAUNCHER_TIME, async {
                    let _ = (&mut out)
                        .take(ACK_LIMIT)
                        .read_to_end(&mut acknowledgement)
                        .await;
                    let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
                    let _ = child.wait().await;
                })
                .await;
            }
            drop(child);
            let acknowledgement = String::from_utf8_lossy(&acknowledgement);
            // Without an acknowledgement, the settling task's one read of the job list, by
            // ReviewQ's name for the job, decides.
            let Some(acknowledged) = acknowledged_job(&acknowledgement) else {
                return LaunchOutcome::Handed(Box::new(LaunchHandOver::Ended));
            };
            let locator = JobLocator {
                home: self.home.clone(),
                checkout: input.checkout.root,
                agent_id: None,
                name: Some(name.clone()),
                job: Some(acknowledged.to_owned()),
            };
            // A write that fails after the job may exist leaves the read to the settling task.
            let Ok(saved) = self.saved_locator(&name, Some(acknowledged)) else {
                return LaunchOutcome::Handed(Box::new(LaunchHandOver::Ended));
            };
            if progress.record_locator(saved).await.is_err() {
                return LaunchOutcome::Handed(Box::new(LaunchHandOver::Ended));
            }
            let mut observed_job = None;
            for delay in [0, 150, 300, 600] {
                if delay != 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                match self
                    .observe_launch_job(&locator, progress.created_at_ms(), Some(LIST_LIMIT))
                    .await
                {
                    Ok(Some(found)) => {
                        observed_job = Some(found);
                        break;
                    }
                    Err(Error::Conflict) => break,
                    _ => {}
                }
            }
            let Some((proof, job)) = observed_job else {
                return LaunchOutcome::Handed(Box::new(LaunchHandOver::Ended));
            };
            if progress
                .record_session(proof.clone(), Some(job))
                .await
                .is_err()
                || progress.register(proof, None, None).await.is_err()
            {
                return LaunchOutcome::Handed(Box::new(LaunchHandOver::Ended));
            }
            LaunchOutcome::Confirmed
        })
    }

    /// One read of Claude Code's job list after the launcher's end, or at an unlinked
    /// session's registration: the session listed for the attempt's job or ReviewQ's name for
    /// it. A read that fails or runs out shows nothing.
    fn settle_launch(&self, check: LaunchCheck) -> BoxFuture<'_, LaunchRead> {
        Box::pin(async move {
            let created_at_ms = check.created_at_ms;
            if !matches!(check.ask, LaunchAsk::Listed) {
                return LaunchRead::Absent { empty: false };
            }
            let Ok(Some(locator)) = JobLocator::of(check) else {
                return LaunchRead::Absent { empty: false };
            };
            match self.observe_launch_job(&locator, created_at_ms, None).await {
                Ok(Some((proof, job))) => LaunchRead::Listed {
                    proof: Box::new(proof),
                    job,
                },
                _ => LaunchRead::Absent { empty: false },
            }
        })
    }

    /// One read of Claude Code's job list for all of `checks` at an unlinked session's
    /// registration, per checkout they name: each launch's session as `settle_launch` finds it.
    fn settle_listed(&self, checks: Vec<LaunchCheck>) -> BoxFuture<'_, Vec<LaunchRead>> {
        Box::pin(async move {
            let mut reads: Vec<LaunchRead> = checks
                .iter()
                .map(|_| LaunchRead::Absent { empty: false })
                .collect();
            let launches: Vec<(usize, JobLocator, i64)> = checks
                .into_iter()
                .enumerate()
                .filter(|(_, check)| matches!(check.ask, LaunchAsk::Listed))
                .filter_map(|(index, check)| {
                    let created_at_ms = check.created_at_ms;
                    let locator = JobLocator::of(check).ok().flatten()?;
                    Some((index, locator, created_at_ms))
                })
                .collect();
            let mut checkouts: Vec<&AbsolutePath> = Vec::new();
            for (_, locator, _) in &launches {
                if !checkouts.contains(&&locator.checkout) {
                    checkouts.push(&locator.checkout);
                }
            }
            for checkout in checkouts {
                let here: Vec<_> = launches
                    .iter()
                    .filter(|(_, locator, _)| &locator.checkout == checkout)
                    .collect();
                let asked = here
                    .iter()
                    .map(|(_, locator, created_at_ms)| (locator, *created_at_ms))
                    .collect();
                let Ok(found) = self.observe_launch_jobs(checkout, asked, None).await else {
                    continue;
                };
                for ((index, _, _), found) in here.into_iter().zip(found) {
                    if let Ok(Some((proof, job))) = found {
                        reads[*index] = LaunchRead::Listed {
                            proof: Box::new(proof),
                            job,
                        };
                    }
                }
            }
            reads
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

    /// The session Claude Code's job list shows running the launch `locator` names, and its job,
    /// from a list of at most `limit` bytes when one is given.
    async fn observe_launch_job(
        &self,
        locator: &JobLocator,
        attempt_started_at_ms: i64,
        limit: Option<usize>,
    ) -> Result<Option<(SessionProof, String)>, Error> {
        self.observe_launch_jobs(
            &locator.checkout,
            vec![(locator, attempt_started_at_ms)],
            limit,
        )
        .await?
        .pop()
        .unwrap_or(Ok(None))
    }

    /// The session Claude Code's job list shows running each of `launches`, a locator with when
    /// its attempt started, and its job, in order, from one read of the list of `checkout` of at
    /// most `limit` bytes when one is given. A launch saved in another home folder or checkout
    /// is refused alone, and matches no job.
    async fn observe_launch_jobs(
        &self,
        checkout: &AbsolutePath,
        launches: Vec<(&JobLocator, i64)>,
        limit: Option<usize>,
    ) -> Result<Vec<Result<Option<(SessionProof, String)>, Error>>, Error> {
        let ours =
            |locator: &JobLocator| locator.home == self.home && &locator.checkout == checkout;
        self.verify_checkout(checkout).await?;
        let wanted = launches
            .iter()
            .map(|(locator, _)| match ours(locator) {
                true => WantedJob {
                    job: locator.job.clone(),
                    session: locator.agent_id.as_ref().map(|id| id.as_str().to_owned()),
                    name: locator.name.clone(),
                },
                false => WantedJob {
                    job: None,
                    session: None,
                    name: None,
                },
            })
            .collect();
        let cwd = checkout.as_path();
        let found = claude_launch_jobs(self.command(cwd), cwd, wanted, limit).await?;
        let mut observed = Vec::with_capacity(found.len());
        for ((locator, attempt_started_at_ms), job) in launches.into_iter().zip(found) {
            observed.push(match job {
                _ if !ours(locator) => Err(Error::Forbidden),
                Ok(Some(job)) => self.launch_proof(locator, attempt_started_at_ms, job).await,
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            });
        }
        Ok(observed)
    }

    /// The session `job`, which the list shows for the launch `locator` names, and the job.
    async fn launch_proof(
        &self,
        locator: &JobLocator,
        attempt_started_at_ms: i64,
        job: Job,
    ) -> Result<Option<(SessionProof, String)>, Error> {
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

/// The job ID of the first line of `output` that reads `backgrounded · <id>`: Claude Code may
/// print other lines above it.
fn acknowledged_job(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let mut header = line.split_whitespace();
        if header.next()? != BACKGROUNDED || header.next()? != "·" {
            return None;
        }
        let job = header.next()?;
        (job.len() <= 64 && job.bytes().all(|byte| byte.is_ascii_alphanumeric())).then_some(job)
    })
}
