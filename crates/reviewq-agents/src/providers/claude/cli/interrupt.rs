//! The whole session's stop: `claude stop` on the job ReviewQ launched, after Claude Code's job
//! list and the guard show the job still runs the pressed turn, and the job list's word on
//! whether it stopped.

use std::process::Stdio;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::sessions::interrupt::{InterruptClaim, InterruptGuard, InterruptState};

use super::Cli;
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::jobs::{Job, JobKind, JobState, claude_job};

impl Cli {
    /// Stops the whole session of the claimed job. Answers `interrupted` when the job list shows
    /// it stopped, `rejected` when its turn already ended, and `None` when the list could not
    /// say, or the job was not running a turn to stop.
    pub(in crate::providers::claude) async fn stop_session(
        &self,
        guard: &InterruptGuard,
    ) -> Option<InterruptState> {
        let claim = guard.claim();
        let Some(job_id) = claim.job.as_deref() else {
            return Some(InterruptState::Rejected);
        };
        let job = self.managed_job(claim).await.ok().flatten()?;
        if job.is_stopped() {
            return Some(InterruptState::Interrupted);
        }
        if matches!(job.state, Some(JobState::Done | JobState::Failed)) {
            return Some(InterruptState::Rejected);
        }
        if job.pid.is_none() || !matches!(job.status.as_deref(), Some("busy" | "waiting")) {
            return None;
        }
        guard.check().await.ok()?;
        let mut child = self
            .command(claim.target.binding().cwd().as_path())
            .args(["stop", job_id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .ok()?;
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        drop(child);
        self.job_stopped(claim)
            .await
            .ok()
            .filter(|stopped| *stopped)
            .map(|_| InterruptState::Interrupted)
    }

    /// Whether Claude Code's job list shows the claimed job stopped.
    pub(in crate::providers::claude) async fn job_stopped(
        &self,
        claim: &InterruptClaim,
    ) -> Result<bool, Error> {
        Ok(self
            .managed_job(claim)
            .await?
            .is_some_and(|job| job.is_stopped()))
    }

    async fn managed_job(&self, claim: &InterruptClaim) -> Result<Option<Job>, Error> {
        let binding = claim.target.binding();
        let identity = binding.identity();
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.home {
            return Err(Error::Forbidden);
        }
        let expected = claim.job.as_deref().ok_or(Error::InvalidRequest)?;
        if expected.is_empty()
            || expected.len() > 64
            || !expected.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return Err(Error::Forbidden);
        }
        let cwd = binding.cwd().as_path();
        let job = claude_job(self.command(cwd), cwd, identity.agent_session_id().as_str()).await?;
        if job.as_ref().is_some_and(|job| {
            !matches!(job.kind, JobKind::Background) || job.id.as_deref() != Some(expected)
        }) {
            return Err(Error::Conflict);
        }
        Ok(job)
    }
}

impl Job {
    fn is_stopped(&self) -> bool {
        matches!(self.state, Some(JobState::Stopped)) && self.pid.is_none()
    }
}
