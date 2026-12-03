//! Launch attempts (`launch_attempts`): admitting one, what the agent reports while it starts
//! it, how it ends, and the restart that settles the ones a stop left open.

use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{
    AgentSessionId, DeliveryId, ReviewId, RunId, SessionKey, SubmissionId,
};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::queue::LaunchStore;
use super::queue::pending::{
    self, ACTORS, LaunchRecord, LaunchRequest, QueuedCancel, QueuedLaunch,
};
use super::receipts::{authorize, previous, receipt_by_id};
use super::{Invocation, LaunchCheck, LaunchInput, LaunchOutcome};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::capabilities::LaunchConfirmation;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::SessionProof;
use crate::rows::parse;
use crate::sessions::linking::lead_terms;
use crate::sessions::session_state::SessionFacts;
use crate::sessions::{HookContext, ObservedInput, RegisterLead};
use crate::settings;

/// An attempt that never reached the agent: a first turn is sent only once its run is
/// registered, and a job starts only once its locator is saved.
const NEVER_REACHED: &str = "state='pending' AND agent_turn_id IS NULL
                    AND run_id IS NULL AND agent_locator IS NULL";

/// An attempt whose launch is still saved in line.
const QUEUED: &str = "EXISTS (SELECT 1 FROM launch_queue q
                    WHERE q.actor=launch_attempts.actor AND q.submission_id=launch_attempts.submission_id)";

#[derive(Deserialize, Serialize)]
pub(super) struct StoredSelection {
    #[serde(flatten)]
    pub(super) invocation: StoredInvocation,
    pub(super) context: Option<String>,
}

/// The two keys of an agent's locator that a receipt reads: the home folder's path bytes, and
/// the job the agent acknowledged, if any.
#[derive(Deserialize)]
pub(super) struct LocatorKeys {
    pub(super) agent_home: Vec<u8>,
    pub(super) job: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum StoredInvocation {
    Custom {
        prompt: String,
    },
    Skill {
        name: String,
        path: std::path::PathBuf,
        args: Option<String>,
    },
}

#[derive(Clone)]
pub struct LaunchReceipt {
    pub id: DeliveryId,
    pub review: ReviewId,
    pub submission: SubmissionId,
    pub state: LaunchState,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub agent_session_id: Option<AgentSessionId>,
    /// The job the agent was seen running, or else the job it acknowledged in its locator.
    pub job: Option<String>,
    /// The private locator the agent recorded before it started anything.
    pub locator: Option<LaunchLocator>,
    /// For an attempt its job confirms, the home folder it started in: the locator's, else
    /// the recorded session's.
    pub agent_home: Option<AbsolutePath>,
    /// The attempt's checkout, read with `agent_home`.
    pub checkout: Option<AbsolutePath>,
    pub observed_input: Option<ObservedInput>,
    pub provider: ProviderId,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl LaunchReceipt {
    /// What the agent is asked about this attempt, with the lead it registered, if known.
    pub(super) fn check(&self, target: Option<LeadTarget>) -> LaunchCheck {
        LaunchCheck {
            delivery: self.id.clone(),
            created_at_ms: self.created_at_ms,
            target,
            locator: self.locator.clone(),
            checkout: self.checkout.clone(),
            agent_id: self.agent_session_id.clone(),
            agent_job_id: self.job.clone(),
            agent_home: self.agent_home.clone(),
        }
    }
}

/// An agent's private record of a launch, saved before it starts anything so a later check
/// can find what it started: JSON the agent writes and reads. Core reads three of its keys:
/// `agent_home`, the home folder's path bytes as an array of numbers; `name`; and `job`,
/// the job the agent acknowledged, or null.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchLocator(pub String);

pub(super) enum LaunchClaim {
    Existing(Box<Snapshot<LaunchReceipt>>),
    Admitted { id: DeliveryId, created_at_ms: i64 },
}

pub struct ObservedLaunchSettings {
    pub model: String,
    pub effort: Option<String>,
}

struct Bound {
    review: ReviewId,
    settings: Revision,
}

impl LaunchStore for Core {
    fn launch_receipt(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
        digest: Option<[u8; 32]>,
    ) -> BoxFuture<'_, Result<Option<Snapshot<LaunchReceipt>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| previous(db, &actor, review.as_ref(), &submission, digest))
                .await
        })
    }

    fn claim_launch(
        &self,
        actor: Actor,
        input: LaunchInput,
        submission: SubmissionId,
        digest: [u8; 32],
    ) -> BoxFuture<'_, Result<LaunchClaim, Error>> {
        Box::pin(async move {
            let needs_turn = self
                .providers()?
                .agents()
                .get(&input.provider)?
                .provider
                .descriptor()
                .capabilities
                .launch_confirmation
                == LaunchConfirmation::Turn;
            self.store()
                .write(move |tx| {
                    let db = &**tx;
                    if let Some(found) =
                        previous(db, &actor, Some(&input.review), &submission, Some(digest))?
                    {
                        return Ok(LaunchClaim::Existing(Box::new(found)));
                    }
                    // One cancelled while it waited never starts, even when it got its slot first.
                    if pending::cancelled(db, &actor, &submission)? {
                        return Err(Error::Conflict);
                    }
                    let identity = crate::queue::identity(db, &input.review)?;
                    authorize(db, &actor, &input.review)?;
                    if identity != input.source.identity
                        || !crate::queue::configured(db, &identity)?
                    {
                        return Err(Error::NotFound);
                    }
                    if settings::revision(db)? != input.settings
                        || input.source.state != MergeRequestState::Open
                    {
                        return Err(Error::StaleRevision);
                    }
                    let current = crate::queue::source(db, &input.review)?;
                    if current != input.source && current != input.prior_source {
                        return Err(Error::StaleRevision);
                    }
                    if input.source.updated_at_ms < current.updated_at_ms
                        && input.source.head_sha != current.head_sha
                    {
                        return Err(Error::StaleRevision);
                    }
                    crate::queue::save_observations(tx, std::slice::from_ref(&input.source))?;
                    let db = &**tx;
                    let id: DeliveryId = parse(&Uuid::new_v4().to_string())?;
                    let created_at_ms = unix_millis().ok_or(Error::Internal)?;
                    db.execute(
                    "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                        settings_revision,source_sha,provider,needs_turn,checkout,common_dir,
                        requested_model,requested_effort,invocation,state,created_at_ms,updated_at_ms)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?15,?9,?10,?11,?12,?13,'pending',?14,?14)",
                    params![
                        id.to_string(),
                        actor.key().as_slice(),
                        submission.as_str(),
                        input.review.as_str(),
                        digest.as_slice(),
                        input.settings.as_sqlite_integer(),
                        input.source.head_sha.as_str(),
                        input.provider.as_str(),
                        bytes(&input.checkout.root),
                        bytes(&input.checkout.common_dir),
                        input.model,
                        input.effort,
                        invocation(&input)?,
                        created_at_ms,
                        needs_turn,
                    ],
                )?;
                    check(db, &actor, &id)?;
                    crate::events::record(tx, &[ResourceKey::Review(Some(input.review))])?;
                    Ok(LaunchClaim::Admitted { id, created_at_ms })
                })
                .await
        })
    }

    fn check_launch(&self, actor: Actor, id: DeliveryId) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| check(db, &actor, &id).map(|_| ()))
                .await
        })
    }

    fn record_locator(
        &self,
        actor: Actor,
        id: DeliveryId,
        locator: LaunchLocator,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let keys: LocatorKeys =
                serde_json::from_str(&locator.0).map_err(|_| Error::Internal)?;
            if let Some(job) = &keys.job {
                validate_job(job)?;
            }
            let before_spawn = keys.job.is_none();
            let locator = locator.0;
            self.store()
                .write(move |tx| {
                    // The first save, made just before the spawn, checks the attempt is still
                    // current in its own transaction: this write may wait for room long after any
                    // earlier check, and the spawn must not follow a stale one.
                    if before_spawn {
                        check(tx, &actor, &id)?;
                    }
                    // Keep the private CLI parameters beside the existing immutable request.
                    // The agent identity columns remain empty until roster readback.
                    let changed = tx.execute(
                        "UPDATE launch_attempts SET agent_locator=json(?3)
                     WHERE id=?1 AND actor=?2 AND needs_turn=0 AND state='pending'
                       AND (agent_locator IS NULL OR (
                         json_extract(agent_locator,'$.agent_home')=json_extract(?3,'$.agent_home')
                         AND json_extract(agent_locator,'$.name')=json_extract(?3,'$.name')
                         AND (json_extract(agent_locator,'$.job') IS NULL OR
                           json_extract(agent_locator,'$.job')=json_extract(?3,'$.job'))))",
                        params![id.as_str(), actor.key().as_slice(), locator],
                    )?;
                    if changed != 1 {
                        return Err(Error::Conflict);
                    }
                    Ok(())
                })
                .await
        })
    }

    fn record_launch_session(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: SessionProof,
        job: Option<String>,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            if let Some(job) = &job {
                validate_job(job)?;
            }
            let binding = proof.binding;
            let issuer = actor.key();
            self.store().write(move |tx| {
                let identity = binding.identity();
                let recorded = tx.execute(
                    "UPDATE launch_attempts SET agent_home=?2,agent_id=?3,
                       observed_model=coalesce(?4,observed_model),observed_effort=coalesce(?5,observed_effort),
                       agent_job_id=coalesce(?10,agent_job_id),
                       updated_at_ms=max(updated_at_ms,?6)
                     WHERE id=?1 AND state='pending' AND actor=?7 AND provider=?8 AND checkout=?9
                       AND (agent_id IS NULL OR (agent_id=?3 AND agent_home=?2))
                       AND (?10 IS NULL OR agent_job_id IS NULL OR agent_job_id=?10)",
                    params![
                        id.as_str(), bytes(identity.agent_home()), identity.agent_session_id().as_str(),
                        settings.as_ref().map(|settings| &settings.model),
                        settings.as_ref().and_then(|settings| settings.effort.as_deref()), unix_millis().ok_or(Error::Internal)?,
                        issuer.as_slice(), identity.provider().as_str(), bytes(binding.cwd()),
                        job,
                    ],
                )?;
                if recorded != 1 {
                    return Err(Error::Conflict);
                }
                let review: String = tx.query_row(
                    "SELECT review_id FROM launch_attempts WHERE id=?1", [id.as_str()], |row| row.get(0)
                )?;
                crate::events::record(tx, &[ResourceKey::Review(Some(parse(&review)?))])?;
                Ok(())
            }).await
        })
    }

    fn record_launch_input(
        &self,
        id: DeliveryId,
        input: ObservedInput,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                let affected = tx.execute(
                    "UPDATE launch_attempts SET agent_turn_id=?2,agent_input_id=?3,updated_at_ms=max(updated_at_ms,?4)
                     WHERE id=?1 AND needs_turn=1 AND run_id IS NOT NULL
                       AND state IN ('pending','uncertain') AND (agent_turn_id IS NULL OR
                         (agent_turn_id=?2 AND agent_input_id=?3))",
                    params![id.to_string(),input.turn_id.as_str(),input.entry_id.as_str(),unix_millis().ok_or(Error::Internal)?],
                )?;
                if affected != 1 { return Err(Error::Conflict); }
                Ok(())
            }).await
        })
    }

    fn register_launch(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: SessionProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<LeadTarget, Error>> {
        Box::pin(async move {
            self.record_launch_session(actor.clone(), id.clone(), proof.clone(), None, settings)
                .await?;
            let terms = lead_terms(self, proof.binding.identity().provider())?;
            self.store()
                .write(move |tx| {
                    let bound = check(tx, &actor, &id)?;
                    register_bound(tx, actor, &id, bound, proof, terms)
                })
                .await
        })
    }

    fn confirm_job_launch(
        &self,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
        proof: SessionProof,
        job: String,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        Box::pin(async move {
            validate_job(&job)?;
            let terms = lead_terms(self, proof.binding.identity().provider())?;
            self.store().write(move |tx| {
                let stored = previous(tx, &actor, Some(&review), &submission, None)?
                    .ok_or(Error::NotFound)?;
                let value = stored.value;
                let identity = proof.binding.identity().clone();
                let (Some(home), Some(checkout)) = (&value.agent_home, &value.checkout) else {
                    return Err(Error::Conflict);
                };
                if identity.provider() != &value.provider
                    || identity.agent_home() != home
                    || proof.binding.cwd() != checkout
                    || value.agent_session_id.as_ref().is_some_and(|expected| expected != identity.agent_session_id())
                    || value.job.as_ref().is_some_and(|expected| expected != &job)
                {
                    return Err(Error::Conflict);
                }
                if value.state != LaunchState::Uncertain {
                    return Ok(Snapshot { cursor: stored.cursor, value });
                }
                let claimed: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM launch_attempts WHERE id<>?1 AND provider=?4 AND agent_home=?2 AND agent_id=?3)",
                    params![value.id.as_str(), bytes(identity.agent_home()), identity.agent_session_id().as_str(), identity.provider().as_str()],
                    |row| row.get(0),
                )?;
                if claimed {
                    return Err(Error::Conflict);
                }
                // The provider already created this job. Reconcile the old attempt even
                // if its original MR head or settings changed after launch.
                let settings = settings::revision(tx)?;
                register_bound(tx, actor, &value.id, Bound { review: review.clone(), settings }, proof, terms)?;
                let time = unix_millis().ok_or(Error::Internal)?;
                tx.execute(
                    "UPDATE launch_attempts SET state='confirmed',agent_home=?2,agent_id=?3,agent_job_id=?4,
                      updated_at_ms=max(updated_at_ms,?5) WHERE id=?1 AND state='uncertain'",
                    params![value.id.as_str(), bytes(identity.agent_home()), identity.agent_session_id().as_str(), job, time],
                )?;
                crate::reports::passes::open_for_launch(tx, value.id.as_str(), time)?;
                crate::events::record(tx, &[ResourceKey::Review(Some(review))])?;
                snapshot(tx, receipt_by_id(tx, &value.id)?)
            }).await
        })
    }

    fn finish_launch(
        &self,
        id: DeliveryId,
        state: LaunchOutcome,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                let state = match state {
                    LaunchOutcome::Confirmed => "confirmed",
                    LaunchOutcome::Rejected => "rejected",
                    LaunchOutcome::Uncertain => "uncertain",
                    LaunchOutcome::NeverStarted => "never-started",
                    // `withdraw_launch` takes an attempt that was never started.
                    LaunchOutcome::NotStarted => return Err(Error::InvalidRequest),
                };
                let time = unix_millis().ok_or(Error::Internal)?;
                let changed = tx.execute(
                    "UPDATE launch_attempts SET state=CASE ?2
                        WHEN 'confirmed' THEN CASE WHEN run_id IS NULL OR (needs_turn=1 AND agent_turn_id IS NULL)
                           THEN 'uncertain' ELSE 'confirmed' END
                        WHEN 'rejected' THEN CASE WHEN agent_id IS NULL THEN 'rejected' ELSE 'uncertain' END
                        WHEN 'never-started' THEN CASE WHEN agent_turn_id IS NULL THEN 'rejected' ELSE 'uncertain' END
                        ELSE 'uncertain' END,
                        -- A conversation the review never reached stays registered as a run of
                        -- the review, as one the person opened would, and the attempt lets go of it.
                        agent_id=CASE WHEN ?2='never-started' AND agent_turn_id IS NULL THEN NULL ELSE agent_id END,
                        agent_home=CASE WHEN ?2='never-started' AND agent_turn_id IS NULL THEN NULL ELSE agent_home END,
                        agent_job_id=CASE WHEN ?2='never-started' AND agent_turn_id IS NULL THEN NULL ELSE agent_job_id END,
                        run_id=CASE WHEN ?2='never-started' AND agent_turn_id IS NULL THEN NULL ELSE run_id END,
                        updated_at_ms=max(updated_at_ms,?3)
                     WHERE id=?1 AND (state='pending' OR (state='uncertain' AND ?2 IN ('confirmed','never-started')))",
                    params![id.to_string(), state, time],
                )?;
                let value = receipt_by_id(tx, &id)?;
                if changed != 0 {
                    crate::reports::passes::open_for_launch(tx, id.as_str(), time)?;
                    crate::events::record(tx, &[ResourceKey::Review(Some(value.review.clone()))])?;
                }
                snapshot(tx, value)
            }).await
        })
    }

    fn withdraw_launch(&self, id: DeliveryId) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    let review: Option<String> = tx
                        .query_row(
                            "DELETE FROM launch_attempts
                         WHERE id=?1 AND state='pending' AND agent_id IS NULL AND run_id IS NULL
                         RETURNING review_id",
                            [id.as_str()],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let Some(review) = review else {
                        return Ok(false);
                    };
                    crate::events::record(tx, &[ResourceKey::Review(Some(parse(&review)?))])?;
                    Ok(true)
                })
                .await
        })
    }

    fn recover_launches(&self) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let actors = ACTORS.map(|actor| actor().key());
            self.store().write(move |tx| {
                let time = unix_millis().ok_or(Error::Internal)?;
                // No launch outlives the process. One that never reached the host is rejected,
                // so its review can be launched again. Any other may have started and is left
                // for the host to settle. The review passes that name an attempt belong to its
                // run, which one that never reached the host has none of.
                // One still saved in line loses its attempt instead and stays in line, so the
                // next start enters it again as if it never had a slot.
                let withdrawn = tx.execute(
                    &format!("DELETE FROM launch_attempts WHERE {NEVER_REACHED} AND {QUEUED}"),
                    [],
                )?;
                let rejected = tx.execute(
                    &format!(
                        "UPDATE launch_attempts SET state='rejected',agent_id=NULL,agent_home=NULL,
                           agent_job_id=NULL,updated_at_ms=max(updated_at_ms,?1)
                         WHERE {NEVER_REACHED}"
                    ),
                    [time],
                )?;
                // Every other attempt still in line may have started, or has ended: its
                // receipt answers for it from now on, so it leaves the line. So does a launch
                // saved by an actor that cannot save one.
                tx.execute(
                    "DELETE FROM launch_queue WHERE actor NOT IN (?1, ?2) OR EXISTS (
                       SELECT 1 FROM launch_attempts l
                       WHERE l.actor=launch_queue.actor AND l.submission_id=launch_queue.submission_id)",
                    params![actors[0].as_slice(), actors[1].as_slice()],
                )?;
                let uncertain = tx.execute(
                    "UPDATE launch_attempts SET state='uncertain',updated_at_ms=max(updated_at_ms,?1)
                     WHERE state='pending'", [time]
                )?;
                if withdrawn + rejected + uncertain != 0 {
                    crate::events::record(tx, &[ResourceKey::Review(None)])?;
                }
                Ok(())
            }).await
        })
    }

    fn queue_launch(
        &self,
        actor: Actor,
        request: LaunchRequest,
    ) -> BoxFuture<'_, Result<i64, Error>> {
        Box::pin(pending::enter(self, actor, request))
    }

    fn cancel_queued_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<QueuedCancel, Error>> {
        Box::pin(pending::cancel(self, actor, submission))
    }

    fn dequeue_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(pending::leave(self, actor, submission))
    }

    fn queued_launches(&self) -> BoxFuture<'_, Result<Vec<QueuedLaunch>, Error>> {
        Box::pin(pending::list(self))
    }

    fn launch_record(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<LaunchRecord, Error>> {
        Box::pin(pending::record(self, actor, review, submission))
    }
}

/// Whether a launch of the context's agent made in the last 30 seconds, in the context's folder
/// and home folder, may still become the context's session.
pub(crate) fn pending_launches(db: &Connection, context: &HookContext) -> Result<bool, Error> {
    let home = context.agent_home.as_path().as_os_str().as_bytes();
    let reserved_home = serde_json::to_string(home).map_err(|_| Error::Internal)?;
    // The provisional hint only drives the companion's bounded startup retries.
    // Linkage still requires the exact registered agent identity and transcript.
    Ok(db.query_row(
        "SELECT EXISTS(
                       SELECT 1 FROM launch_attempts l JOIN reviews r USING(review_id)
                       JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
                       WHERE l.provider=?6 AND l.checkout=?2 AND l.created_at_ms>?3
                         AND l.agent_id=?1 AND l.agent_home=?4 AND l.state IN ('pending','confirmed','uncertain')
                       UNION ALL
                       SELECT 1 FROM launch_attempts l JOIN reviews r USING(review_id)
                       JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
                       JOIN settings_repositories b ON b.project_id=r.project_id AND b.checkout=l.checkout AND b.common_dir=l.common_dir
                       WHERE l.provider=?6 AND l.checkout=?2 AND l.created_at_ms>?3
                         AND l.agent_id IS NULL AND l.state='pending'
                         AND json_extract(l.agent_locator,'$.agent_home')=?5)",
        params![
            context.session_id.as_str(),
            context.cwd.as_path().as_os_str().as_bytes(),
            unix_millis().ok_or(Error::Internal)?.saturating_sub(30_000),
            home,
            reserved_home,
            context.provider.as_str(),
        ],
        |row| row.get(0),
    )?)
}

/// The job a lead was launched with, which an interrupt stops: `None` for a lead whose launch
/// a first turn confirms and that has no job, and `Forbidden` for a lead no single live attempt
/// launched.
pub(crate) fn interrupt_job(db: &Connection, target: &LeadTarget) -> Result<Option<String>, Error> {
    let address = target.binding().identity();
    let (count, distinct_jobs, job, needs_turn): (i64, i64, Option<String>, bool) = db.query_row(
        "SELECT count(*),count(DISTINCT agent_job_id),min(agent_job_id),coalesce(max(needs_turn),0)
         FROM launch_attempts
         WHERE run_id=?1 AND provider=?2 AND agent_id=?3
           AND state IN ('pending','confirmed','uncertain')",
        params![
            target.run_id().as_str(),
            address.provider().as_str(),
            address.agent_session_id().as_str()
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    match (needs_turn, count, distinct_jobs, job) {
        (true, count, 0, None) if count > 0 => Ok(None),
        (false, _, 1, Some(job))
            if !job.is_empty()
                && job.len() <= 64
                && job.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Ok(Some(job))
        }
        _ => Err(Error::Forbidden),
    }
}

fn register_bound(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    id: &DeliveryId,
    bound: Bound,
    proof: SessionProof,
    (descriptor, facts): (&'static AgentDescriptor, SessionFacts),
) -> Result<LeadTarget, Error> {
    let found = tx.query_row(
        "SELECT run_id FROM launch_attempts WHERE id=?1",
        [id.as_str()],
        |row| row.get::<_, Option<String>>(0),
    )?;
    if let Some(run) = found {
        return crate::sessions::lead_for_run(tx, &parse(&run)?)?
            .filter(|target| {
                target.binding() == &proof.binding && target.review_id() == &bound.review
            })
            .ok_or(Error::Conflict);
    }
    let identity = proof.binding.identity();
    let source = crate::queue::source(tx, &bound.review)?;
    let session_key = descriptor
        .session_key(identity.agent_session_id())
        .map_err(|_| Error::Internal)?;
    let registered = crate::sessions::linking::register(
        tx,
        actor,
        RegisterLead {
            expected_settings: bound.settings,
            review: source,
            provider: identity.provider().clone(),
            agent_home: identity.agent_home().clone(),
            agent_session_id: identity.agent_session_id().clone(),
            session_key,
            cwd: proof.binding.cwd().clone(),
            native_source: proof.source,
            activity: proof.activity,
            metadata: proof.metadata,
            metadata_told: descriptor.capabilities.metadata,
            facts,
        },
    )?
    .value;
    if registered.review_id() != &bound.review {
        return Err(Error::Conflict);
    }
    let changed = tx.execute(
        "UPDATE launch_attempts SET run_id=?2,updated_at_ms=max(updated_at_ms,?3)
         WHERE id=?1 AND state IN ('pending','uncertain')",
        params![
            id.as_str(),
            registered.run_id().as_str(),
            unix_millis().ok_or(Error::Internal)?
        ],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    Ok(registered)
}

fn validate_job(job: &str) -> Result<(), Error> {
    if job.is_empty()
        || job.len() > 256
        || !job
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

fn check(db: &Connection, actor: &Actor, id: &DeliveryId) -> Result<Bound, Error> {
    let mut query = db.prepare_cached(
        "SELECT a.review_id,a.settings_revision FROM launch_attempts a
         JOIN reviews r USING(review_id)
         JOIN settings_repositories b ON b.project_id=r.project_id AND b.checkout=a.checkout AND b.common_dir=a.common_dir
         JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE a.id=?1 AND a.actor=?2 AND a.state='pending' AND r.state='open' AND r.head_sha=a.source_sha",
    )?;
    let mut rows = query.query(params![id.to_string(), actor.key().as_slice()])?;
    let row = rows.next()?.ok_or(Error::StaleRevision)?;
    let review = parse(crate::rows::text(row, 0)?)?;
    authorize(db, actor, &review)?;
    let settings = Revision::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?;
    if settings::revision(db)? != settings {
        return Err(Error::StaleRevision);
    }
    Ok(Bound { review, settings })
}

fn bytes(path: &AbsolutePath) -> &[u8] {
    path.as_path().as_os_str().as_bytes()
}

fn invocation(input: &LaunchInput) -> Result<String, Error> {
    let invocation = match &input.invocation {
        Invocation::Custom { prompt } => StoredInvocation::Custom {
            prompt: prompt.clone(),
        },
        Invocation::Skill { skill, args } => StoredInvocation::Skill {
            path: skill.path.as_path().to_owned(),
            name: skill.name.clone(),
            args: args.clone(),
        },
    };
    let encoded = serde_json::to_string(&StoredSelection {
        invocation,
        context: input.context.clone(),
    })
    .map_err(|_| Error::Internal)?;
    if encoded.len() > 153600 {
        return Err(Error::PayloadTooLarge);
    }
    Ok(encoded)
}
