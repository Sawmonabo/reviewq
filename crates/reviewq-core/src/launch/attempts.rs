//! Launch attempts (`launch_attempts`): admitting one, what the agent reports while it starts
//! it, how it ends, and the restart that settles the ones a stop left open.

use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_platform::process::ProcessIdentity;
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
use tokio::sync::oneshot;
use uuid::Uuid;

use super::progress::{LaunchEnd, LaunchHandOver, LaunchVerdict};
use super::queue::LaunchStore;
use super::queue::pending::{
    self, ACTORS, LaunchRecord, LaunchRequest, QueuedCancel, QueuedLaunch,
};
use super::receipts::{authorize, previous, receipt_by_id};
use super::{Invocation, LaunchInput};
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

pub(super) struct Bound {
    pub(super) review: ReviewId,
    pub(super) settings: Revision,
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

    fn register_launch(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: SessionProof,
        settings: Option<ObservedLaunchSettings>,
        server: Option<ProcessIdentity>,
    ) -> BoxFuture<'_, Result<LeadTarget, Error>> {
        Box::pin(async move {
            self.record_launch_session(actor.clone(), id.clone(), proof.clone(), None, settings)
                .await?;
            let terms = lead_terms(self, proof.binding.identity().provider())?;
            self.store()
                .write(move |tx| {
                    let bound = check(tx, &actor, &id)?;
                    register_bound(tx, actor, &id, bound, proof, terms, server)
                })
                .await
        })
    }

    fn finish_launch(
        &self,
        id: DeliveryId,
        end: LaunchEnd,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    let time = unix_millis().ok_or(Error::Internal)?;
                    let run: Option<String> = tx
                        .query_row(
                            "SELECT run_id FROM launch_attempts WHERE id=?1",
                            [id.as_str()],
                            |row| row.get(0),
                        )
                        .optional()?
                        .flatten();
                    let changed = match &end {
                        LaunchEnd::Confirmed => tx.execute(
                            "UPDATE launch_attempts SET state='confirmed',updated_at_ms=max(updated_at_ms,?2)
                             WHERE id=?1 AND state='pending' AND run_id IS NOT NULL
                               AND (needs_turn=0 OR agent_turn_id IS NOT NULL)",
                            params![id.as_str(), time],
                        )?,
                        // A turn the arrival rule found confirms a pending attempt, or one it
                        // ended without proof while it holds its conversation.
                        LaunchEnd::Arrived(input) => tx.execute(
                            "UPDATE launch_attempts SET state='confirmed',agent_turn_id=?2,agent_input_id=?3,
                               updated_at_ms=max(updated_at_ms,?4)
                             WHERE id=?1 AND needs_turn=1 AND run_id IS NOT NULL
                               AND (state='pending' OR (state='rejected' AND agent_id IS NOT NULL))",
                            params![
                                id.as_str(),
                                input.turn_id.as_str(),
                                input.entry_id.as_ref().map(|entry| entry.as_str()),
                                time
                            ],
                        )?,
                        LaunchEnd::Unproved => tx.execute(
                            "UPDATE launch_attempts SET state='rejected',updated_at_ms=max(updated_at_ms,?2)
                             WHERE id=?1 AND state='pending' AND needs_turn=1 AND agent_turn_id IS NULL",
                            params![id.as_str(), time],
                        )?,
                        // A conversation the review never reached stays registered as a run of
                        // the review, as one the person opened would, and the attempt lets go
                        // of it; one a read showed empty is removed with it.
                        LaunchEnd::NeverStarted | LaunchEnd::Empty => tx.execute(
                            "UPDATE launch_attempts SET state='rejected',agent_id=NULL,agent_home=NULL,
                               agent_job_id=NULL,run_id=NULL,updated_at_ms=max(updated_at_ms,?2)
                             WHERE id=?1 AND agent_turn_id IS NULL
                               AND (state='pending' OR (state='rejected' AND agent_id IS NOT NULL))",
                            params![id.as_str(), time],
                        )?,
                    };
                    if changed != 0
                        && let (LaunchEnd::Empty, Some(run)) = (&end, &run)
                    {
                        crate::sessions::unused_run::remove_unused_run(tx, &parse(run)?)?;
                    }
                    let value = receipt_by_id(tx, &id)?;
                    if changed != 0 {
                        crate::reports::passes::open_for_launch(tx, id.as_str(), time)?;
                        crate::events::record(tx, &[ResourceKey::Review(Some(value.review.clone()))])?;
                    }
                    snapshot(tx, value)
                })
                .await
        })
    }

    fn drop_unreached_run(
        &self,
        id: DeliveryId,
    ) -> BoxFuture<'_, Result<Option<Snapshot<LaunchReceipt>>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    let dropped: Option<(String, Option<String>)> = tx
                        .query_row(
                            "DELETE FROM launch_attempts
                             WHERE id=?1 AND state='pending' AND agent_turn_id IS NULL
                             RETURNING review_id, run_id",
                            [id.as_str()],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    let Some((review, run)) = dropped else {
                        return Ok(Some(snapshot(tx, receipt_by_id(tx, &id)?)?));
                    };
                    if let Some(run) = run {
                        crate::sessions::unused_run::remove_unused_run(tx, &parse(&run)?)?;
                    }
                    crate::events::record(tx, &[ResourceKey::Review(Some(parse(&review)?))])?;
                    Ok(None)
                })
                .await
        })
    }

    fn hand_over(
        &self,
        id: DeliveryId,
        over: LaunchHandOver,
        verdict: Option<oneshot::Sender<LaunchVerdict>>,
    ) {
        super::settling::hand_over(self, id, over, verdict);
    }

    fn recover_launches(&self) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let actors = ACTORS.map(|actor| actor().key());
            self.store().write(move |tx| {
                let time = unix_millis().ok_or(Error::Internal)?;
                // No launch outlives the process. One that never reached the host is rejected,
                // so its review can be launched again. Any other may have started and is left
                // for the settling task. The review passes that name an attempt belong to its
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
                // Every other pending attempt stays pending, and the settling task reads the
                // agent's record of it.
                if withdrawn + rejected != 0 {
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
                         AND l.agent_id=?1 AND l.agent_home=?4 AND l.state IN ('pending','confirmed')
                       UNION ALL
                       SELECT 1 FROM launch_attempts l JOIN reviews r USING(review_id)
                       JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
                       JOIN settings_repositories b ON b.project_id=r.project_id AND b.checkout=l.checkout AND b.common_dir=l.common_dir
                       WHERE l.provider=?6 AND l.checkout=?2 AND l.created_at_ms>?3
                         AND l.agent_id IS NULL
                         AND (l.state='pending' OR (l.state='rejected' AND l.agent_locator IS NOT NULL))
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
           AND state IN ('pending','confirmed')",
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

/// Registers the run of the session `proof` names for the attempt `id`, pending or rejected
/// without a session, with `server`, the agent's server process that holds its conversation.
pub(super) fn register_bound(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    id: &DeliveryId,
    bound: Bound,
    proof: SessionProof,
    (descriptor, facts): (&'static AgentDescriptor, SessionFacts),
    server: Option<ProcessIdentity>,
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
            source_path: proof.source,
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
        "UPDATE launch_attempts SET run_id=?2,server_process=?4,updated_at_ms=max(updated_at_ms,?3)
         WHERE id=?1 AND (state='pending' OR (state='rejected' AND needs_turn=0 AND agent_id IS NULL))",
        params![
            id.as_str(),
            registered.run_id().as_str(),
            unix_millis().ok_or(Error::Internal)?,
            server.as_ref().map(ProcessIdentity::to_text),
        ],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
    Ok(registered)
}

pub(super) fn validate_job(job: &str) -> Result<(), Error> {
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

pub(super) fn bytes(path: &AbsolutePath) -> &[u8] {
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
