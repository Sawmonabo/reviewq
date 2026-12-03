//! Running one launch attempt: the handle the agent reports through while it starts the
//! review, the recorded end, and the hand-over to the settling task at the launcher's cut.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::ids::DeliveryId;
use tokio::sync::oneshot;

use super::LaunchInput;
use super::attempts::{LaunchLocator, LaunchReceipt, ObservedLaunchSettings};
use super::queue::LaunchStore;
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{AgentProvider, SessionProof};
use crate::retry::until_recorded;
use crate::sessions::{AgentReply, ArrivedInput, NextRead, SettleRead};

/// One durable attempt. The provider checks it at each effect boundary.
#[derive(Clone)]
pub struct LaunchProgress {
    store: Arc<dyn LaunchStore>,
    actor: Actor,
    id: DeliveryId,
    created_at_ms: i64,
}

impl LaunchProgress {
    pub fn id(&self) -> DeliveryId {
        self.id.clone()
    }

    pub fn created_at_ms(&self) -> i64 {
        self.created_at_ms
    }

    pub async fn check(&self) -> Result<(), Error> {
        self.store
            .check_launch(self.actor.clone(), self.id.clone())
            .await
    }

    /// Registers the run of the session `proof` names, and the agent's server process that
    /// holds its conversation, `server`, whose end ends the watch of a launch without proof.
    pub async fn register(
        &self,
        proof: SessionProof,
        settings: Option<ObservedLaunchSettings>,
        server: Option<ProcessIdentity>,
    ) -> Result<LeadTarget, Error> {
        self.store
            .register_launch(self.actor.clone(), self.id.clone(), proof, settings, server)
            .await
    }

    /// Saves the agent's private `locator` of the pending attempt. Without a `job` key, the
    /// save made just before the agent starts anything, it also checks the attempt as `check`
    /// does, in the same transaction.
    pub async fn record_locator(&self, locator: LaunchLocator) -> Result<(), Error> {
        self.store
            .record_locator(self.actor.clone(), self.id.clone(), locator)
            .await
    }

    pub async fn record_session(
        &self,
        proof: SessionProof,
        job: Option<String>,
    ) -> Result<(), Error> {
        self.store
            .record_launch_session(self.actor.clone(), self.id.clone(), proof, job, None)
            .await
    }
}

/// How the agent's start of a launch ended.
pub enum LaunchOutcome {
    Confirmed,
    /// The review's first turn arrived, as this input.
    Arrived(ArrivedInput),
    Rejected,
    /// Nothing was sent to the host: ReviewQ was busy, or could not reach the host, or the host
    /// refused the first turn in a way that ran nothing. The attempt is withdrawn with any run
    /// it registered, so the same submission can start it again, and the caller reads `Busy`,
    /// which the line waits out.
    NotStarted,
    /// The review never reached the host: no conversation was made, or the one made never got
    /// the review's first turn. The attempt ends rejected and lets go of any conversation,
    /// which stays registered as a run of the review, and the review can be launched again.
    NeverStarted,
    /// The first turn was written and nothing proves it arrived: the attempt ends rejected
    /// holding its conversation and run, and the settling task watches it with `read`.
    Unproved(Box<SettleRead>),
    /// The launcher's cut came before its result: the settling task takes the attempt.
    Handed(Box<LaunchHandOver>),
}

/// What the settling task takes of a launch at its launcher's cut.
pub enum LaunchHandOver {
    /// The first turn was written: its reply, when it has not come yet, and what the arrival
    /// rule's read knows of it.
    Written {
        reply: Option<BoxFuture<'static, AgentReply>>,
        read: Box<SettleRead>,
    },
    /// The launcher ended before the launch showed in the agent's list.
    Ended,
}

/// How a launch in line ended.
#[derive(Clone)]
pub enum LaunchStart {
    /// The submission was saved before; its receipt, as saved.
    Existing(Snapshot<LaunchReceipt>),
    /// A new attempt was admitted and ran to this recorded end.
    Finished(Snapshot<LaunchReceipt>),
}

/// What the settling task decided of a launch its launch task waits for.
pub(crate) enum LaunchVerdict {
    /// The agent refused the first turn in a way that ran nothing: the attempt and its run
    /// are gone, and the launch tries again from the line.
    Retry,
    Ended(Box<Snapshot<LaunchReceipt>>),
}

/// How the start of an attempt left it: recorded, or with the settling task.
pub(super) enum Ran {
    Finished(Box<Snapshot<LaunchReceipt>>),
    Handed(oneshot::Receiver<LaunchVerdict>),
}

/// How the store records an attempt's end.
#[derive(Clone)]
pub(crate) enum LaunchEnd {
    Confirmed,
    /// Confirmed by its first turn, as this input.
    Arrived(ArrivedInput),
    /// Rejected, letting go of any conversation and run it holds.
    NeverStarted,
    /// Rejected, holding its conversation and run while the settling task watches it.
    Unproved,
    /// Rejected, and the run it registered removed with it unless another row holds the run:
    /// a read showed its conversation holds no turn at all.
    Empty,
}

/// Starts the attempt `id` on `agent` and records how it ended, or hands it to the settling
/// task. The record is made by `until_recorded`, so neither a caller that stops waiting nor a
/// busy store can leave the attempt pending while the service runs.
pub(super) async fn run_launch(
    store: Arc<dyn LaunchStore>,
    agent: Arc<dyn AgentProvider>,
    actor: Actor,
    id: DeliveryId,
    created_at_ms: i64,
    input: LaunchInput,
) -> Result<Ran, Error> {
    let progress = LaunchProgress {
        store: store.clone(),
        actor,
        id: id.clone(),
        created_at_ms,
    };
    let end = match agent.launcher().launch(input, progress).await {
        LaunchOutcome::Handed(over) => return Ok(hand_over(store.as_ref(), id, *over)),
        LaunchOutcome::Unproved(read) => {
            let receipt = recorded(&store, &id, LaunchEnd::Unproved).await?;
            let read = Box::new(SettleRead {
                watching: true,
                ..*read
            });
            let over = LaunchHandOver::Written { reply: None, read };
            store.hand_over(id, over, None);
            return Ok(Ran::Finished(Box::new(receipt)));
        }
        LaunchOutcome::Arrived(input) => LaunchEnd::Arrived(input),
        LaunchOutcome::Confirmed => LaunchEnd::Confirmed,
        // A refusal of the start lets go of any conversation the attempt registered.
        LaunchOutcome::Rejected | LaunchOutcome::NeverStarted => LaunchEnd::NeverStarted,
        LaunchOutcome::NotStarted => {
            let withdrawn = until_recorded({
                let (store, id) = (store.clone(), id.clone());
                move || {
                    let (store, id) = (store.clone(), id.clone());
                    async move { store.drop_unreached_run(id).await }
                }
            });
            // A withdraw that finds the attempt settled answers with its receipt.
            return withdrawn
                .await?
                .map(|receipt| Ran::Finished(Box::new(receipt)))
                .ok_or(Error::Busy);
        }
    };
    match (recorded(&store, &id, end.clone()).await, end) {
        // An arrival the store could not record is read again by the settling task.
        (Err(error), LaunchEnd::Arrived(input)) if !matches!(error, Error::Busy) => {
            let read = SettleRead {
                turn: Some(input.turn_id),
                server: None,
                watching: false,
                latest_only: false,
                written_at_ms: None,
                next: NextRead::default(),
            };
            let over = LaunchHandOver::Written {
                reply: None,
                read: Box::new(read),
            };
            Ok(hand_over(store.as_ref(), id, over))
        }
        (recorded, _) => recorded.map(|receipt| Ran::Finished(Box::new(receipt))),
    }
}

fn hand_over(store: &dyn LaunchStore, id: DeliveryId, over: LaunchHandOver) -> Ran {
    let (verdict, settled) = oneshot::channel();
    store.hand_over(id, over, Some(verdict));
    Ran::Handed(settled)
}

async fn recorded(
    store: &Arc<dyn LaunchStore>,
    id: &DeliveryId,
    end: LaunchEnd,
) -> Result<Snapshot<LaunchReceipt>, Error> {
    let (store, id) = (store.clone(), id.clone());
    until_recorded(move || {
        let (store, id, end) = (store.clone(), id.clone(), end.clone());
        async move { store.finish_launch(id, end).await }
    })
    .await
}
