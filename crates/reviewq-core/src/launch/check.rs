//! Checking an uncertain launch against what its agent's own record shows, and when a
//! conversation that shows no turn proves it never started.

use std::collections::HashMap;
use std::sync::Mutex;

use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId};
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::fs::AbsolutePath;
use tokio::time::Instant;

use super::State;
use super::attempts::{LaunchLocator, LaunchReceipt};
use super::progress::NativeLaunchResult;
use super::queue::LaunchStore;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::capabilities::LaunchConfirmation;
use crate::providers::agents::provider::{AgentLauncher, SessionProof};
use crate::sessions::ObservedInput;
use crate::sessions::identity::LeadTarget;
use crate::{Core, Error};

/// What an agent is asked about an attempt whose outcome ReviewQ does not know: the attempt,
/// the lead it registered when it registered one, the locator the agent recorded, and the
/// attempt's own columns, which an agent reads when its locator lacks them.
#[derive(Clone)]
pub struct LaunchCheck {
    pub delivery: DeliveryId,
    /// When the attempt was admitted, in Unix milliseconds.
    pub created_at_ms: i64,
    /// The run's lead the attempt registered, for a check by the lead's turn.
    pub target: Option<LeadTarget>,
    pub locator: Option<LaunchLocator>,
    /// The attempt's checkout, for a check by job.
    pub checkout: Option<AbsolutePath>,
    pub agent_id: Option<AgentSessionId>,
    /// The job the agent was seen running, or else the job it acknowledged.
    pub agent_job_id: Option<String>,
    /// The home folder the attempt started in: the locator's, else the recorded session's.
    pub agent_home: Option<AbsolutePath>,
}

/// What the agent's own record shows of an uncertain attempt.
pub enum LaunchCheckResult {
    /// The job the agent started for the attempt, with the session it runs.
    JobFound {
        proof: Box<SessionProof>,
        job: String,
    },
    /// The attempt's first turn started in the lead's conversation, as this input.
    TurnStarted(ObservedInput),
    /// The lead's conversation holds no turn at all.
    NoTurn,
    /// The agent cannot tell now.
    Unknown,
}

/// When each uncertain attempt's conversation was first read as never started, on the
/// process's monotonic clock. A first turn written just before the attempt became uncertain
/// may not show yet, so one such read proves nothing: only a second one, `LONG` or
/// more after the first, does. The wall clock is never used, as a step of it (a host waking
/// from sleep) would make the wait pass at once. The memory is bounded and lost on restart;
/// losing a note only costs another pair of reads.
#[derive(Default)]
pub(super) struct NeverStartedReads(Mutex<HashMap<DeliveryId, Instant>>);

impl NeverStartedReads {
    const LIMIT: usize = 1024;

    /// What the lead's conversation proves of the uncertain attempt `check` names, read by
    /// `launcher`: `NoTurn` only for a read made `LONG` or more after an earlier read that
    /// also showed it; until then `Unknown`. A read that shows the turn forgets the earlier
    /// note, so a turn seen in between always confirms the launch.
    pub(super) async fn read(
        &self,
        launcher: &dyn AgentLauncher,
        check: LaunchCheck,
    ) -> Result<LaunchCheckResult, Error> {
        let id = check.delivery.clone();
        // The wait is measured from the end of the first read to the start of this one, so a
        // slow read never shortens it.
        let started = Instant::now();
        let readback = launcher.check_launch(check).await;
        let mut first = self.0.lock().map_err(|_| Error::Internal)?;
        Ok(match readback? {
            LaunchCheckResult::NoTurn => {
                if first.len() >= Self::LIMIT && !first.contains_key(&id) {
                    first.clear();
                }
                let since = *first.entry(id.clone()).or_insert_with(Instant::now);
                if started.duration_since(since) >= LONG {
                    first.remove(&id);
                    LaunchCheckResult::NoTurn
                } else {
                    LaunchCheckResult::Unknown
                }
            }
            LaunchCheckResult::TurnStarted(input) => {
                first.remove(&id);
                LaunchCheckResult::TurnStarted(input)
            }
            LaunchCheckResult::JobFound { .. } | LaunchCheckResult::Unknown => {
                LaunchCheckResult::Unknown
            }
        })
    }
}

/// The saved attempt `receipt`, with what the agent can prove of an uncertain one recorded. A
/// store or agent that cannot answer now leaves the attempt as it was saved, so a reply about
/// a saved attempt is never an error, and `busy` from a start always means nothing was saved.
pub(super) async fn check_uncertain(
    core: &Core,
    state: &State,
    actor: Actor,
    receipt: Snapshot<LaunchReceipt>,
) -> Result<Snapshot<LaunchReceipt>, Error> {
    Ok(prove(core, state, actor, receipt.clone())
        .await
        .unwrap_or(receipt))
}

async fn prove(
    core: &Core,
    state: &State,
    actor: Actor,
    receipt: Snapshot<LaunchReceipt>,
) -> Result<Snapshot<LaunchReceipt>, Error> {
    let value = &receipt.value;
    if value.state != LaunchState::Uncertain {
        return Ok(receipt);
    }
    let agent = &core.providers()?.agents().get(value.provider)?.provider;
    if agent.descriptor().capabilities.launch_confirmation == LaunchConfirmation::Job {
        if value.agent_home.is_none() {
            return Ok(receipt);
        }
        if !agent.has_program() {
            return Ok(receipt);
        }
        let Some(_slot) = state.queue.try_slot() else {
            return Ok(receipt);
        };
        let Ok(LaunchCheckResult::JobFound { proof, job }) =
            agent.launcher().check_launch(value.check(None)).await
        else {
            return Ok(receipt);
        };
        return match core
            .confirm_claude_launch(
                actor,
                value.review.clone(),
                value.submission.clone(),
                *proof,
                job,
            )
            .await
        {
            Err(Error::Conflict) => Ok(receipt),
            result => result,
        };
    }
    // A review confirmed by its first turn has that turn sent only once its run is registered,
    // and the run is let go only when the attempt ends rejected, so an attempt without one
    // never reached the agent.
    if value.run.is_none() {
        return core
            .finish_launch(value.id.clone(), NativeLaunchResult::NeverStarted)
            .await;
    }
    if value.observed_input.is_some() {
        return core
            .finish_launch(value.id.clone(), NativeLaunchResult::Confirmed)
            .await;
    }
    if !agent.has_program() {
        return Ok(receipt);
    }
    let selected = core
        .sessions()
        .resolve_selection(actor.clone(), value.review.clone(), value.run.clone())
        .await?
        .value;
    let Some(target) = selected.lead().filter(|target| {
        Some(target.session_key()) == value.session.as_ref()
            && Some(target.binding().identity().native_id()) == value.native.as_ref()
    }) else {
        return Ok(receipt);
    };
    let check = value.check(Some(target.clone()));
    let input = match state.never_started.read(agent.launcher(), check).await {
        Ok(LaunchCheckResult::TurnStarted(input)) => input,
        // Two reads `LONG` apart showed the review never started, so the attempt ends
        // rejected and the review can be launched again. After the first, it stays uncertain.
        Ok(LaunchCheckResult::NoTurn) => {
            return core
                .finish_launch(value.id.clone(), NativeLaunchResult::NeverStarted)
                .await;
        }
        Ok(LaunchCheckResult::JobFound { .. } | LaunchCheckResult::Unknown) | Err(_) => {
            return Ok(receipt);
        }
    };
    let current = core
        .launch_receipt(
            actor,
            Some(value.review.clone()),
            value.submission.clone(),
            None,
        )
        .await?
        .ok_or(Error::NotFound)?;
    if current.value.state != LaunchState::Uncertain {
        return Ok(current);
    }
    core.record_launch_input(value.id.clone(), input).await?;
    core.finish_launch(value.id.clone(), NativeLaunchResult::Confirmed)
        .await
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use futures_util::future::BoxFuture;
    use reviewq_protocol::ids::DeliveryId;
    use reviewq_utils::fs::AbsolutePath;

    use super::{LaunchCheck, LaunchCheckResult, NeverStartedReads};
    use crate::Error;
    use crate::launch::{LaunchInput, LaunchProgress, NativeLaunchResult};
    use crate::providers::agents::identity::{AgentBinding, AgentIdentity, SessionTarget};
    use crate::providers::agents::provider::{AgentLauncher, Model, SkillOption};
    use crate::sessions::ObservedInput;
    use crate::sessions::identity::{HostProvider, LeadTarget};

    /// A conversation that shows no turn, or, once `started`, the review's turn.
    struct Host {
        started: Mutex<bool>,
    }

    impl AgentLauncher for Host {
        fn models(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>, Error>> {
            unreachable!()
        }

        fn skills(&self, _: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
            unreachable!()
        }

        fn skill_prompt(&self, _: &str, _: Option<&str>) -> String {
            unreachable!()
        }

        fn launch(&self, _: LaunchInput, _: LaunchProgress) -> BoxFuture<'_, NativeLaunchResult> {
            unreachable!()
        }

        fn check_launch(&self, _: LaunchCheck) -> BoxFuture<'_, Result<LaunchCheckResult, Error>> {
            let started = *self.started.lock().unwrap();
            Box::pin(async move {
                Ok(if started {
                    LaunchCheckResult::TurnStarted(ObservedInput {
                        turn_id: "turn".parse().unwrap(),
                        entry_id: "entry".parse().unwrap(),
                    })
                } else {
                    LaunchCheckResult::NoTurn
                })
            })
        }
    }

    fn label(readback: LaunchCheckResult) -> &'static str {
        match readback {
            LaunchCheckResult::TurnStarted(_) => "started",
            LaunchCheckResult::NoTurn => "never started",
            LaunchCheckResult::JobFound { .. } | LaunchCheckResult::Unknown => "unknown",
        }
    }

    /// A first turn written just before the launch became uncertain may not show yet, so a
    /// turnless conversation proves the launch never started only on a second read a full
    /// `LONG` later, timed by the process's own clock; a turn seen in between starts
    /// the count over.
    #[tokio::test(start_paused = true)]
    async fn never_started_needs_two_turnless_reads_the_longest_wait_apart() {
        let profile = AbsolutePath::from_canonical("/codex".into()).unwrap();
        let lead = LeadTarget::new(
            SessionTarget::new(
                "review".parse().unwrap(),
                "run".parse().unwrap(),
                "session".parse().unwrap(),
            ),
            AgentBinding::new(
                AgentIdentity::new(
                    HostProvider::Codex,
                    profile.clone(),
                    "thread".parse().unwrap(),
                ),
                profile,
            ),
        );
        let id: DeliveryId = "11111111-1111-4111-8111-111111111111".parse().unwrap();
        let host = Host {
            started: Mutex::new(false),
        };
        let check = LaunchCheck {
            delivery: id,
            created_at_ms: 0,
            target: Some(lead),
            locator: None,
            checkout: None,
            agent_id: None,
            agent_job_id: None,
            agent_home: None,
        };
        let reads = NeverStartedReads::default();
        let read = async |by: Duration| {
            tokio::time::advance(by).await;
            label(reads.read(&host, check.clone()).await.unwrap())
        };
        assert_eq!(read(Duration::ZERO).await, "unknown");
        assert_eq!(read(Duration::from_secs(54)).await, "unknown");
        assert_eq!(read(Duration::from_secs(1)).await, "never started");

        assert_eq!(read(Duration::ZERO).await, "unknown");
        *host.started.lock().unwrap() = true;
        assert_eq!(read(Duration::from_secs(30)).await, "started");
        *host.started.lock().unwrap() = false;
        assert_eq!(read(Duration::from_secs(30)).await, "unknown");
    }
}
