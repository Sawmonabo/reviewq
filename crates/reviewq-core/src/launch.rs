//! Launching a review on an agent: preparing the exact launch against one verified MR,
//! checkout and catalogue, the line every launch waits in, its attempt and receipt, and the
//! check of an attempt whose outcome is not known.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::launch as dto;
use reviewq_protocol::api::sessions::HostProviderDto;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{DeliveryId, GitSha, ReviewId, SubmissionId};
use reviewq_protocol::tools::managing::StartReview;
use reviewq_store::Schema;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use self::queue::LaunchStore;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::provider::{AgentLauncher, SessionProof};
use crate::sessions::ObservedInput;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::settings::NativeSkills;
use crate::{Core, Error};

pub use attempts::{ClaudeLaunchLocator, LaunchReceipt, ObservedLaunchSettings};
pub(crate) use attempts::{interrupt_job, pending_launches};
pub use prepare::{
    Invocation, InvocationDraft, LaunchInput, LaunchPreparation, LaunchSelection, selection,
};
pub use progress::{LaunchProgress, LaunchReadback, NativeLaunchResult};
pub use queue::{Entered, InLine, LaunchQueueState, WaitCause};
pub use receipts::{
    LaunchDetails, RequestEvidence, RequestInput, RequestInputSlot, project_receipt,
    project_request_evidence, project_run_launch,
};
pub(crate) use receipts::{request_evidence, run_launch_details};

mod attempts;
mod check;
mod circuit_breaker;
mod prepare;
mod progress;
mod queue;
mod receipts;

/// Launch's own tables: the attempts, the saved line, and the request evidence an older build
/// recorded, kept read-only.
pub(crate) const SCHEMA: Schema = Schema::new("launch", &[include_str!("launch/tables.sql")]);

/// The model readers this installation has, one per agent.
#[derive(Default)]
pub struct NativeModels {
    pub codex: Option<Arc<dyn AgentLauncher>>,
    pub claude: Option<Arc<dyn AgentLauncher>>,
}

impl NativeModels {
    /// The model reader of `provider`: `PreconditionFailed` when this installation has none
    /// set up, which no retry changes.
    pub fn reader(&self, provider: HostProvider) -> Result<&dyn AgentLauncher, Error> {
        match provider {
            HostProvider::Codex => self.codex.as_deref(),
            HostProvider::Claude => self.claude.as_deref(),
        }
        .ok_or(Error::PreconditionFailed)
    }
}

pub trait NativeLauncher: AgentLauncher {
    /// What the conversation `target` shows of the launch attempt `id`.
    fn reconcile(
        &self,
        _target: LeadTarget,
        _id: DeliveryId,
    ) -> BoxFuture<'_, Result<LaunchReadback<ObservedInput>, Error>> {
        Box::pin(async { Ok(LaunchReadback::Unknown) })
    }

    fn reconcile_job(
        &self,
        _locator: ClaudeLaunchLocator,
        _created_at_ms: i64,
    ) -> BoxFuture<'_, Result<Option<(SessionProof, String)>, Error>> {
        Box::pin(async { Ok(None) })
    }
}

/// The launchers this installation has, one per agent.
#[derive(Default)]
pub struct NativeLaunchers {
    pub codex: Option<Arc<dyn NativeLauncher>>,
    pub claude: Option<Arc<dyn NativeLauncher>>,
}

impl NativeLaunchers {
    /// The launcher of `provider`: `PreconditionFailed` when this installation has none set
    /// up, which no retry changes.
    pub fn select(&self, provider: HostProvider) -> Result<Arc<dyn NativeLauncher>, Error> {
        match provider {
            HostProvider::Codex => self.codex.clone(),
            HostProvider::Claude => self.claude.clone(),
        }
        .ok_or(Error::PreconditionFailed)
    }
}

/// What launching holds between calls: the line of launches, the first "never started" read
/// of each uncertain launch, and what a launch reads from and starts on. The service holds
/// one.
pub struct State {
    /// The launches waiting for, or holding, a slot.
    queue: queue::LaunchQueue,
    /// The first "never started" read of each uncertain launch, for the two-read rule.
    never_started: check::NeverStartedReads,
    launchers: NativeLaunchers,
    models: NativeModels,
    skills: NativeSkills,
    source: Arc<crate::settings::State>,
    sends_allowed: bool,
}

impl State {
    /// A line whose slots allow no launch when `launches_allowed` is false refuses one at
    /// once instead of holding it for a slot that never frees. `stopping` turns true when the
    /// service begins to stop, before its store closes.
    pub fn new(
        launches_allowed: bool,
        stopping: watch::Receiver<bool>,
        launchers: NativeLaunchers,
        models: NativeModels,
        skills: NativeSkills,
        source: Arc<crate::settings::State>,
        sends_allowed: bool,
    ) -> Self {
        Self {
            queue: queue::LaunchQueue::new(launches_allowed, stopping),
            never_started: check::NeverStartedReads::default(),
            launchers,
            models,
            skills,
            source,
            sends_allowed,
        }
    }

    /// Where the launch `submission` of `actor` for `review` is, if it is in line or ended
    /// unsaved while the service runs.
    pub fn stage(
        &self,
        actor: &Actor,
        review: &ReviewId,
        submission: &SubmissionId,
    ) -> Option<InLine> {
        self.queue.stage(actor, review, submission)
    }
}

/// What launching does for a caller.
pub struct Launch<'a> {
    core: &'a Core,
}

impl Launch<'_> {
    /// What the launch of the requested review on its agent may choose from.
    pub async fn catalog(
        &self,
        state: &State,
        actor: Actor,
        request: dto::RunCatalogRequest,
    ) -> Result<Snapshot<dto::Catalog>, Error> {
        let found = prepare::load(
            self.core,
            state,
            actor,
            request.review_id.clone(),
            provider(request.provider),
        )
        .await?;
        let value = found.value;
        let result = dto::Catalog {
            review_id: request.review_id,
            provider: request.provider,
            settings_revision: value.settings,
            checkout: receipts::path(&value.checkout.root)?,
            default_skill: value.default_skill.map(receipts::skill).transpose()?,
            skills: value
                .skills
                .into_iter()
                .map(|option| {
                    Ok::<_, Error>(dto::AvailableSkill {
                        name: option.skill.name,
                        path: receipts::path(&option.skill.path)?,
                        description: option.description,
                    })
                })
                .collect::<Result<_, _>>()?,
            models: value
                .models
                .into_iter()
                .map(|value| dto::Model {
                    id: value.id,
                    label: value.label,
                    is_default: value.is_default,
                    default_effort: value.default_effort,
                    efforts: value.efforts,
                })
                .collect(),
        };
        Ok(Snapshot {
            value: result,
            cursor: found.cursor,
        })
    }

    /// The exact launch the request would start, with the prompt the lead would receive.
    pub async fn prepare(
        &self,
        state: &State,
        actor: Actor,
        request: dto::PrepareRequest,
    ) -> Result<Snapshot<dto::Preview>, Error> {
        let selection = selection(
            request.invocation,
            request.context,
            request.model,
            request.effort,
        )?;
        let prepared = prepare::load(
            self.core,
            state,
            actor,
            request.review_id,
            provider(request.provider),
        )
        .await?;
        let input = prepared.value.select(selection)?;
        Ok(Snapshot {
            value: prepare::preview(input)?,
            cursor: prepared.cursor,
        })
    }

    /// Starts the launch a dashboard start's body asks for. It answers once the launch is
    /// saved in line: the launch runs in the service whether or not the page waits, and the
    /// page follows it by reading its receipt.
    pub async fn start(
        &self,
        state: &State,
        actor: Actor,
        body: &[u8],
    ) -> Result<ReceiptReply, Error> {
        let command = LaunchCommand::from_dashboard(body)?;
        let (review, submission) = (command.review.clone(), command.submission.clone());
        let stored = match self.execute(state, actor.clone(), command).await? {
            Started::Saved(stored) => *stored,
            Started::Lined(entered) if matches!(entered.stage(), LaunchQueueState::Ended(_)) => {
                self.ended(state, actor, entered)
                    .await
                    .map_err(receipts::unsaved_refusal)?
            }
            Started::Lined(entered) => {
                let cause = match entered.stage() {
                    LaunchQueueState::Queued(cause) => cause,
                    _ => None,
                };
                return Ok(ReceiptReply::Unsaved(receipts::queued(
                    &review,
                    &submission,
                    entered.since_ms(),
                    cause,
                )?));
            }
        };
        ReceiptReply::saved(stored)
    }

    /// The receipt of the launch `submission` of `review`, wherever it is.
    pub async fn receipt(
        &self,
        state: &State,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
    ) -> Result<ReceiptReply, Error> {
        let stored = match self.find(state, actor, &review, &submission).await? {
            LaunchFound::Saved(stored) => *stored,
            LaunchFound::Unsaved(unsaved @ (Unsaved::Queued(..) | Unsaved::Starting(_))) => {
                let (since_ms, cause) = match unsaved {
                    Unsaved::Queued(since_ms, cause) => (since_ms, cause),
                    Unsaved::Starting(since_ms) => (since_ms, None),
                    _ => return Err(Error::Internal),
                };
                return Ok(ReceiptReply::Unsaved(receipts::queued(
                    &review,
                    &submission,
                    since_ms,
                    cause,
                )?));
            }
            LaunchFound::Unsaved(Unsaved::Refused(error)) => {
                return Err(receipts::unsaved_refusal(error));
            }
            LaunchFound::Unsaved(Unsaved::Unknown) => return Err(Error::NotFound),
        };
        ReceiptReply::saved(stored)
    }

    /// Withdraws the launch `submission` of `review` while it waits for a slot, or waits out
    /// a passing failure: it leaves the line and the saved line, and a later start of the same
    /// submission is refused. One that holds a slot, was claimed or ended is `Conflict`, which
    /// its receipt explains; one never seen is `NotFound`.
    pub async fn cancel(
        &self,
        state: &State,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
    ) -> Result<(), Error> {
        state
            .queue
            .withdraw(self.core, &actor, &review, &submission)
            .await
    }

    /// The attempt saved for `submission` of `actor` under the request digest `digest`, with
    /// what the host can prove of an uncertain one recorded.
    pub async fn saved(
        &self,
        state: &State,
        actor: Actor,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> Result<Option<Snapshot<LaunchReceipt>>, Error> {
        let found = self
            .core
            .launch_receipt(actor.clone(), None, submission, Some(digest))
            .await?;
        match found {
            Some(found) => Ok(Some(
                check::check_uncertain(self.core, state, actor, found).await?,
            )),
            None => Ok(None),
        }
    }

    /// Starts the launch `command` describes, unless its submission was saved before or is in
    /// line already, which it then joins.
    pub async fn execute(
        &self,
        state: &State,
        actor: Actor,
        command: LaunchCommand,
    ) -> Result<Started, Error> {
        execute(self.core, state, actor, command).await
    }

    /// The receipt of the launch `entered` once it ended, or `None` once it is back in line
    /// after it held a slot, or withdrawn.
    pub async fn settled(
        &self,
        state: &State,
        actor: Actor,
        entered: Entered,
    ) -> Option<Result<Snapshot<LaunchReceipt>, Error>> {
        Some(match entered.settled().await? {
            Ok(progress::LaunchStart::Existing(found)) => {
                check::check_uncertain(self.core, state, actor, found).await
            }
            Ok(progress::LaunchStart::Finished(receipt)) => Ok(receipt),
            Err(error) => Err(error),
        })
    }

    /// The receipt of the launch `entered` once it ended, however long it waits for its slot.
    pub async fn ended(
        &self,
        state: &State,
        actor: Actor,
        entered: Entered,
    ) -> Result<Snapshot<LaunchReceipt>, Error> {
        match entered.ended().await? {
            progress::LaunchStart::Existing(found) => {
                check::check_uncertain(self.core, state, actor, found).await
            }
            progress::LaunchStart::Finished(receipt) => Ok(receipt),
        }
    }

    /// The launch `submission` of `actor` for `review`: its saved attempt, then where the
    /// line holds it, then its saved place in line. The attempt and the saved place are read
    /// at one moment before the line, and a launch leaves the line before its saved place,
    /// which it keeps until after its attempt is saved, so a launch that saves and ends
    /// between the reads is still found in one of them.
    pub async fn find(
        &self,
        state: &State,
        actor: Actor,
        review: &ReviewId,
        submission: &SubmissionId,
    ) -> Result<LaunchFound, Error> {
        let record = self
            .core
            .launch_record(actor.clone(), Some(review.clone()), submission.clone())
            .await?;
        if let queue::pending::LaunchRecord::Saved(found) = record {
            return Ok(LaunchFound::Saved(Box::new(
                check::check_uncertain(self.core, state, actor, *found).await?,
            )));
        }
        let unsaved = match state.queue.stage(&actor, review, submission) {
            Some(InLine { stage, since_ms }) => Unsaved::of(stage, since_ms),
            None => match record {
                queue::pending::LaunchRecord::Queued(since_ms) => Unsaved::Queued(since_ms, None),
                _ => Unsaved::Unknown,
            },
        };
        if !matches!(unsaved, Unsaved::Starting(_)) {
            return Ok(LaunchFound::Unsaved(unsaved));
        }
        Ok(
            match self
                .core
                .launch_receipt(
                    actor.clone(),
                    Some(review.clone()),
                    submission.clone(),
                    None,
                )
                .await?
            {
                Some(found) => LaunchFound::Saved(Box::new(
                    check::check_uncertain(self.core, state, actor, found).await?,
                )),
                None => LaunchFound::Unsaved(unsaved),
            },
        )
    }

    /// Makes every launch that cannot have outlived the process startable again, at start-up.
    pub async fn recover_on_start(&self) -> Result<(), Error> {
        self.core.recover_launches().await
    }

    /// Enters again the launches a restart found saved in line; the service calls it once it
    /// is operational.
    pub async fn resume_saved(&self, state: &State) {
        queue::pending::resume_saved(self.core, state).await;
    }
}

/// A launch's receipt as the dashboard reads it: saved, with the cursor it was read at, or in
/// line with nothing saved yet.
pub enum ReceiptReply {
    Saved(Snapshot<dto::Receipt>),
    Unsaved(dto::Receipt),
}

impl ReceiptReply {
    fn saved(stored: Snapshot<LaunchReceipt>) -> Result<Self, Error> {
        Ok(Self::Saved(Snapshot {
            value: project_receipt(stored.value)?,
            cursor: stored.cursor,
        }))
    }
}

/// One launch as its requester asked for it.
pub struct LaunchCommand {
    pub(crate) review: ReviewId,
    pub(crate) provider: HostProvider,
    pub(crate) submission: SubmissionId,
    pub(crate) selection: LaunchSelection,
    pub(crate) expected_revision: Option<Revision>,
    pub(crate) expected_sha: Option<GitSha>,
    pub(crate) digest: [u8; 32],
    pub(crate) requester: queue::pending::LaunchRequester,
    /// The request's canonical bytes, which `digest` is of, as the line saves them.
    pub(crate) request: String,
}

impl LaunchCommand {
    /// The launch a dashboard start asks for, read from its body as sent, or as the line
    /// saved it.
    pub fn from_dashboard(bytes: &[u8]) -> Result<Self, Error> {
        let input: dto::StartRequest = decode(bytes)?;
        let request = serde_json::to_string(&input).map_err(|_| Error::Internal)?;
        Ok(Self {
            review: input.review_id,
            provider: provider(input.provider),
            submission: input.submission_id,
            selection: selection(
                Some(input.invocation),
                input.context,
                input.model,
                input.effort,
            )?,
            expected_revision: Some(input.expected_settings_revision),
            expected_sha: Some(input.source_sha),
            digest: Sha256::digest(&request).into(),
            requester: queue::pending::LaunchRequester::Dashboard,
            request,
        })
    }

    /// The launch the `start_review` tool asks for with `args`, on `review`, or as the line
    /// saved it.
    pub fn from_tool(args: StartReview, review: ReviewId) -> Result<Self, Error> {
        let request = serde_json::to_string(&args).map_err(|_| Error::Internal)?;
        Ok(Self {
            review,
            provider: provider(args.provider),
            submission: args.submission_id,
            selection: selection(args.invocation, args.context, args.model, args.effort)?,
            expected_revision: None,
            expected_sha: args.expected_sha,
            digest: Sha256::digest(&request).into(),
            requester: queue::pending::LaunchRequester::Agent,
            request,
        })
    }
}

/// What a start found: the attempt saved before, or the launch in line.
pub enum Started {
    Saved(Box<Snapshot<LaunchReceipt>>),
    Lined(Entered),
}

/// What is known of one launch.
pub enum LaunchFound {
    /// Its saved attempt, with what the host proves of an uncertain one recorded.
    Saved(Box<Snapshot<LaunchReceipt>>),
    Unsaved(Unsaved),
}

/// A launch with no saved attempt.
pub enum Unsaved {
    /// Waiting for a slot since then, in Unix milliseconds, and waiting out this cause when a
    /// passing failure holds it.
    Queued(i64, Option<WaitCause>),
    /// Holding a slot, in line since then: being checked or claimed.
    Starting(i64),
    /// Ended with nothing saved, for this reason.
    Refused(Error),
    /// Never entered, or ended unsaved so long ago that the reason is gone.
    Unknown,
}

impl Unsaved {
    /// Where a launch is, from its stage in the line.
    pub fn of(stage: LaunchQueueState, since_ms: i64) -> Self {
        match stage {
            LaunchQueueState::Queued(cause) => Self::Queued(since_ms, cause),
            LaunchQueueState::Withdrawn => Self::Unknown,
            LaunchQueueState::Ended(ended) => match *ended {
                Err(error) => Self::Refused(error),
                // One that just ended saved is read from the store on the next read.
                Ok(_) => Self::Starting(since_ms),
            },
            LaunchQueueState::Running => Self::Starting(since_ms),
        }
    }
}

impl Core {
    pub fn launch(&self) -> Launch<'_> {
        Launch { core: self }
    }
}

/// Starts the launch `command` describes, unless its submission was saved before or is in
/// line already, which it then joins. It is saved in line before it waits there. The launch
/// is prepared only once it has a slot, just before it is claimed, so the MR, checkout and
/// catalogue it is checked against are current however long it waited, and no more launches
/// read GitLab and the host at once than there are slots.
async fn execute(
    core: &Core,
    state: &State,
    actor: Actor,
    command: LaunchCommand,
) -> Result<Started, Error> {
    let LaunchCommand {
        review,
        provider,
        submission,
        selection,
        expected_revision,
        expected_sha,
        digest,
        requester,
        request,
    } = command;
    if let Some(found) = core
        .launch_receipt(
            actor.clone(),
            Some(review.clone()),
            submission.clone(),
            Some(digest),
        )
        .await?
    {
        return Ok(Started::Saved(Box::new(
            check::check_uncertain(core, state, actor, found).await?,
        )));
    }
    if !state.sends_allowed {
        return Err(Error::Forbidden);
    }
    let host = state.launchers.select(provider)?;
    let preparer = Arc::new(prepare::Preparer::new(core, state));
    let (reader, lined) = (actor.clone(), review.clone());
    // Prepared afresh for each try the line makes, so a later one checks the MR as it is then.
    let prepare = move || {
        let (preparer, reader, review) = (preparer.clone(), reader.clone(), review.clone());
        let (selection, expected_sha) = (selection.clone(), expected_sha.clone());
        async move {
            let prepared = preparer.load(reader, review, provider).await?;
            let refused = |error| queue::Blocked {
                error,
                on: WaitCause::ReviewQ,
            };
            let input = prepared.value.select(selection).map_err(refused)?;
            if expected_revision.is_some_and(|revision| revision != input.settings)
                || expected_sha
                    .as_ref()
                    .is_some_and(|sha| &input.source.head_sha != sha)
            {
                return Err(refused(Error::StaleRevision));
            }
            Ok(input)
        }
    };
    let request = queue::pending::LaunchRequest {
        review: lined,
        submission,
        digest,
        requester,
        request,
    };
    let entered = state
        .queue
        .enter(
            Arc::new(core.clone()),
            host,
            provider,
            actor,
            request,
            prepare,
        )
        .await?;
    Ok(Started::Lined(entered))
}

fn provider(value: HostProviderDto) -> HostProvider {
    match value {
        HostProviderDto::Codex => HostProvider::Codex,
        HostProviderDto::Claude => HostProvider::Claude,
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}
