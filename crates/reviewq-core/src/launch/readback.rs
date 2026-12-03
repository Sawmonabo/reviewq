//! When a conversation that shows no turn proves an uncertain launch never started.

use std::collections::HashMap;
use std::sync::Mutex;

use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::time::Instant;

use super::{LaunchReadback, NativeLauncher};
use crate::Error;
use crate::sessions::ObservedInput;
use crate::sessions::identity::LeadTarget;

/// When each uncertain attempt's conversation was first read as never started, on the
/// process's monotonic clock. A first turn written just before the attempt became uncertain
/// may not show yet, so one such read proves nothing: only a second one, `LONG` or
/// more after the first, does. The wall clock is never used, as a step of it (a host waking
/// from sleep) would make the wait pass at once. The memory is bounded and lost on restart;
/// losing a note only costs another pair of reads.
#[derive(Default)]
pub struct NeverStartedReads(Mutex<HashMap<DeliveryId, Instant>>);

impl NeverStartedReads {
    const LIMIT: usize = 1024;

    /// What the conversation `target` proves of the uncertain attempt `id`, read by `host`:
    /// `NeverStarted` only for a read made `LONG` or more after an earlier read that
    /// also showed it; until then `Unknown`. A read that shows the turn forgets the earlier
    /// note, so a turn seen in between always confirms the launch.
    pub async fn read(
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

    impl super::NativeLauncher for Host {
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
