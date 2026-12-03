//! Checking an uncertain launch against what its host's own record shows, and when a
//! conversation that shows no turn proves it never started.

use std::collections::HashMap;
use std::sync::Mutex;

use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::time::Instant;

use super::attempts::LaunchReceipt;
use super::progress::{LaunchReadback, NativeLaunchResult};
use super::queue::LaunchStore;
use super::{NativeLauncher, State};
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::sessions::ObservedInput;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::{Core, Error};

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

    /// What the conversation `target` proves of the uncertain attempt `id`, read by `host`:
    /// `NeverStarted` only for a read made `LONG` or more after an earlier read that
    /// also showed it; until then `Unknown`. A read that shows the turn forgets the earlier
    /// note, so a turn seen in between always confirms the launch.
    pub(super) async fn read(
        &self,
        host: &dyn NativeLauncher,
        target: LeadTarget,
        id: DeliveryId,
    ) -> Result<LaunchReadback<ObservedInput>, Error> {
        // The wait is measured from the end of the first read to the start of this one, so a
        // slow read never shortens it.
        let started = Instant::now();
        let readback = host.reconcile(target, id.clone()).await;
        let mut first = self.0.lock().map_err(|_| Error::Internal)?;
        Ok(match readback? {
            LaunchReadback::NeverStarted => {
                if first.len() >= Self::LIMIT && !first.contains_key(&id) {
                    first.clear();
                }
                let since = *first.entry(id.clone()).or_insert_with(Instant::now);
                if started.duration_since(since) >= LONG {
                    first.remove(&id);
                    LaunchReadback::NeverStarted
                } else {
                    LaunchReadback::Unknown
                }
            }
            LaunchReadback::Started(input) => {
                first.remove(&id);
                LaunchReadback::Started(input)
            }
            LaunchReadback::Unknown => LaunchReadback::Unknown,
        })
    }
}

/// The saved attempt `receipt`, with what the host can prove of an uncertain one recorded. A
/// store or host that cannot answer now leaves the attempt as it was saved, so a reply about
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
    if value.provider == HostProvider::Claude {
        let Some(locator) = value.claude.clone() else {
            return Ok(receipt);
        };
        let Ok(host) = state.launchers.select(value.provider) else {
            return Ok(receipt);
        };
        let Some(_slot) = state.queue.try_slot() else {
            return Ok(receipt);
        };
        let Ok(Some((proof, job))) = host.reconcile_job(locator, value.created_at_ms).await else {
            return Ok(receipt);
        };
        return match core
            .confirm_claude_launch(
                actor,
                value.review.clone(),
                value.submission.clone(),
                proof,
                job,
            )
            .await
        {
            Err(Error::Conflict) => Ok(receipt),
            result => result,
        };
    }
    // A Codex review's first turn is sent only once its run is registered, and the run is let
    // go only when the attempt ends rejected, so an attempt without one never reached Codex.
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
    let Ok(host) = state.launchers.select(value.provider) else {
        return Ok(receipt);
    };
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
    let input = match state
        .never_started
        .read(host.as_ref(), target.clone(), value.id.clone())
        .await
    {
        Ok(LaunchReadback::Started(input)) => input,
        // Two reads `LONG` apart showed the review never started, so the attempt ends
        // rejected and the review can be launched again. After the first, it stays uncertain.
        Ok(LaunchReadback::NeverStarted) => {
            return core
                .finish_launch(value.id.clone(), NativeLaunchResult::NeverStarted)
                .await;
        }
        Ok(LaunchReadback::Unknown) | Err(_) => return Ok(receipt),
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

    use super::NeverStartedReads;
    use crate::Error;
    use crate::launch::{LaunchInput, LaunchProgress, LaunchReadback, NativeLaunchResult};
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

        fn launch(&self, _: LaunchInput, _: LaunchProgress) -> BoxFuture<'_, NativeLaunchResult> {
            unreachable!()
        }
    }

    impl crate::launch::NativeLauncher for Host {
        fn reconcile(
            &self,
            _: LeadTarget,
            _: DeliveryId,
        ) -> BoxFuture<'_, Result<LaunchReadback<ObservedInput>, Error>> {
            let started = *self.started.lock().unwrap();
            Box::pin(async move {
                Ok(if started {
                    LaunchReadback::Started(ObservedInput {
                        turn_id: "turn".parse().unwrap(),
                        entry_id: "entry".parse().unwrap(),
                    })
                } else {
                    LaunchReadback::NeverStarted
                })
            })
        }
    }

    fn label<T>(readback: LaunchReadback<T>) -> &'static str {
        match readback {
            LaunchReadback::Started(_) => "started",
            LaunchReadback::NeverStarted => "never started",
            LaunchReadback::Unknown => "unknown",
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
        let reads = NeverStartedReads::default();
        let read = async |by: Duration| {
            tokio::time::advance(by).await;
            label(reads.read(&host, lead.clone(), id.clone()).await.unwrap())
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
