use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, ReviewId, RunId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Core;
use crate::Error;
use crate::access::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::hosts::identity::{HostProvider, LeadTarget};
use crate::hosts::{HostProof, ObservedInput, RegisterLead};
use crate::launch::{
    ClaudeLaunchLocator, Invocation, LaunchClaim, LaunchDetails, LaunchInput, LaunchReceipt,
    LaunchRecord, LaunchRequest, LaunchStore, NativeLaunchResult, ObservedLaunchSettings,
    QueuedCancel, QueuedLaunch,
};
use crate::sqlite::queue::{
    identity_for_review, lead_for_run, parse, path, save_observations, source_for_review, text,
};
use crate::sqlite::workspace::{
    actor_key, allow_review, configured, provider_label, scope, settings_revision,
};

mod queue;

const RECEIPT: &str =
    "review_id, submission_id, state, run_id, session_key, native_id, created_at_ms, updated_at_ms,
     id, provider, native_job_id, native_turn_id, native_entry_id, profile, checkout,
     CASE WHEN provider='claude' THEN json_extract(invocation,'$.claude') END AS claude_locator";

#[derive(Deserialize, Serialize)]
struct StoredSelection {
    #[serde(flatten)]
    invocation: StoredInvocation,
    context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude: Option<StoredClaudeLocator>,
}

#[derive(Deserialize, Serialize)]
struct StoredClaudeLocator {
    profile: Vec<u8>,
    name: String,
    job: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredInvocation {
    Custom {
        prompt: String,
    },
    Skill {
        name: String,
        path: std::path::PathBuf,
        args: Option<String>,
    },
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
            self.store()
                .write(move |tx| {
                    let db = &**tx;
                    if let Some(found) =
                        previous(db, &actor, Some(&input.review), &submission, Some(digest))?
                    {
                        return Ok(LaunchClaim::Existing(Box::new(found)));
                    }
                    // One cancelled while it waited never starts, even when it got its slot first.
                    if queue::cancelled(db, &actor, &submission)? {
                        return Err(Error::Conflict);
                    }
                    let identity = identity_for_review(db, &input.review)?;
                    authorize(db, &actor, &input.review)?;
                    if identity != input.source.identity || !configured(db, &identity)? {
                        return Err(Error::NotFound);
                    }
                    if settings_revision(db)? != input.settings
                        || input.source.state != MergeRequestState::Open
                    {
                        return Err(Error::StaleRevision);
                    }
                    let current = source_for_review(db, &input.review)?;
                    if current != input.source && current != input.prior_source {
                        return Err(Error::StaleRevision);
                    }
                    if input.source.updated_at_ms < current.updated_at_ms
                        && input.source.head_sha != current.head_sha
                    {
                        return Err(Error::StaleRevision);
                    }
                    save_observations(tx, std::slice::from_ref(&input.source))?;
                    let db = &**tx;
                    let id: DeliveryId = parse(&Uuid::new_v4().to_string())?;
                    let created_at_ms = unix_millis().ok_or(Error::Internal)?;
                    db.execute(
                    "INSERT INTO launch_attempts(id,actor,submission_id,review_id,request_digest,
                        settings_revision,source_sha,provider,checkout,common_dir,requested_model,
                        requested_effort,invocation,state,created_at_ms,updated_at_ms)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'pending',?14,?14)",
                    params![
                        id.to_string(),
                        actor_key(&actor).as_slice(),
                        submission.as_str(),
                        input.review.as_str(),
                        digest.as_slice(),
                        input.settings.as_sqlite_integer(),
                        input.source.head_sha.as_str(),
                        provider_label(input.provider),
                        bytes(&input.checkout.root),
                        bytes(&input.checkout.common_dir),
                        input.model,
                        input.effort,
                        invocation(&input)?,
                        created_at_ms,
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

    fn record_claude_locator(
        &self,
        actor: Actor,
        id: DeliveryId,
        profile: AbsolutePath,
        name: String,
        job: Option<String>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            if let Some(job) = &job {
                validate_job(job)?;
            }
            let before_spawn = job.is_none();
            let locator = serde_json::to_string(&StoredClaudeLocator {
                profile: bytes(&profile).to_vec(),
                name,
                job,
            })
            .map_err(|_| Error::Internal)?;
            self.store()
                .write(move |tx| {
                    // The first save, made just before the spawn, checks the attempt is still
                    // current in its own transaction: this write may wait for room long after any
                    // earlier check, and the spawn must not follow a stale one.
                    if before_spawn {
                        check(tx, &actor, &id)?;
                    }
                    // Keep the private CLI parameters with the existing immutable request.
                    // The native identity columns remain empty until roster readback.
                    let changed = tx.execute(
                    "UPDATE launch_attempts SET invocation=json_set(invocation,'$.claude',json(?3))
                     WHERE id=?1 AND actor=?2 AND provider='claude' AND state='pending'
                       AND (json_extract(invocation,'$.claude') IS NULL OR (
                         json_extract(invocation,'$.claude.profile')=json_extract(?3,'$.profile')
                         AND json_extract(invocation,'$.claude.name')=json_extract(?3,'$.name')
                         AND (json_extract(invocation,'$.claude.job') IS NULL OR
                           json_extract(invocation,'$.claude.job')=json_extract(?3,'$.job'))))",
                    params![id.as_str(), actor_key(&actor).as_slice(), locator],
                )?;
                    if changed != 1 {
                        return Err(Error::Conflict);
                    }
                    Ok(())
                })
                .await
        })
    }

    fn record_launch_native(
        &self,
        actor: Actor,
        id: DeliveryId,
        proof: HostProof,
        job: Option<String>,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            if let Some(job) = &job {
                validate_job(job)?;
            }
            let binding = proof.binding;
            let issuer = actor_key(&actor);
            self.store().write(move |tx| {
                let native = binding.identity();
                let recorded = tx.execute(
                    "UPDATE launch_attempts SET profile=?2,native_id=?3,
                       observed_model=coalesce(?4,observed_model),observed_effort=coalesce(?5,observed_effort),
                       native_job_id=coalesce(?10,native_job_id),
                       updated_at_ms=max(updated_at_ms,?6)
                     WHERE id=?1 AND state='pending' AND actor=?7 AND provider=?8 AND checkout=?9
                       AND (native_id IS NULL OR (native_id=?3 AND profile=?2))
                       AND (?10 IS NULL OR native_job_id IS NULL OR native_job_id=?10)",
                    params![
                        id.as_str(), bytes(native.profile()), native.native_id().as_str(),
                        settings.as_ref().map(|settings| &settings.model),
                        settings.as_ref().and_then(|settings| settings.effort.as_deref()), unix_millis().ok_or(Error::Internal)?,
                        issuer.as_slice(), provider_label(native.provider()), bytes(binding.cwd()),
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
                    "UPDATE launch_attempts SET native_turn_id=?2,native_entry_id=?3,updated_at_ms=max(updated_at_ms,?4)
                     WHERE id=?1 AND provider='codex' AND run_id IS NOT NULL
                       AND state IN ('pending','uncertain') AND (native_turn_id IS NULL OR
                         (native_turn_id=?2 AND native_entry_id=?3))",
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
        proof: HostProof,
        settings: Option<ObservedLaunchSettings>,
    ) -> BoxFuture<'_, Result<LeadTarget, Error>> {
        Box::pin(async move {
            self.record_launch_native(actor.clone(), id.clone(), proof.clone(), None, settings)
                .await?;
            self.store()
                .write(move |tx| {
                    let bound = check(tx, &actor, &id)?;
                    register_bound(tx, actor, &id, bound, proof)
                })
                .await
        })
    }

    fn confirm_claude_launch(
        &self,
        actor: Actor,
        review: ReviewId,
        submission: SubmissionId,
        proof: HostProof,
        job: String,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        Box::pin(async move {
            validate_job(&job)?;
            self.store().write(move |tx| {
                let stored = previous(tx, &actor, Some(&review), &submission, None)?
                    .ok_or(Error::NotFound)?;
                let value = stored.value;
                let native = proof.binding.identity().clone();
                let locator = value.claude.as_ref().ok_or(Error::Conflict)?;
                if native.provider() != HostProvider::Claude
                    || native.profile() != &locator.profile
                    || proof.binding.cwd() != &locator.checkout
                    || locator.native.as_ref().is_some_and(|expected| expected != native.native_id())
                    || locator.job.as_ref().is_some_and(|expected| expected != &job)
                {
                    return Err(Error::Conflict);
                }
                if value.state != LaunchState::Uncertain {
                    return Ok(Snapshot { cursor: stored.cursor, value });
                }
                let claimed: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM launch_attempts WHERE id<>?1 AND provider='claude' AND profile=?2 AND native_id=?3)",
                    params![value.id.as_str(), bytes(native.profile()), native.native_id().as_str()],
                    |row| row.get(0),
                )?;
                if claimed {
                    return Err(Error::Conflict);
                }
                // The provider already created this job. Reconcile the old attempt even
                // if its original MR head or settings changed after launch.
                let settings = settings_revision(tx)?;
                register_bound(tx, actor, &value.id, Bound { review: review.clone(), settings }, proof)?;
                let time = unix_millis().ok_or(Error::Internal)?;
                tx.execute(
                    "UPDATE launch_attempts SET state='confirmed',profile=?2,native_id=?3,native_job_id=?4,
                      updated_at_ms=max(updated_at_ms,?5) WHERE id=?1 AND state='uncertain'",
                    params![value.id.as_str(), bytes(native.profile()), native.native_id().as_str(), job, time],
                )?;
                crate::sqlite::ledger::passes::open_for_launch(tx, value.id.as_str(), time)?;
                crate::events::record(tx, &[ResourceKey::Review(Some(review))])?;
                snapshot(tx, receipt_by_id(tx, &value.id)?)
            }).await
        })
    }

    fn finish_launch(
        &self,
        id: DeliveryId,
        state: NativeLaunchResult,
    ) -> BoxFuture<'_, Result<Snapshot<LaunchReceipt>, Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                let state = match state {
                    NativeLaunchResult::Confirmed => "confirmed",
                    NativeLaunchResult::Rejected => "rejected",
                    NativeLaunchResult::Uncertain => "uncertain",
                    NativeLaunchResult::NeverStarted => "never-started",
                    // `withdraw_launch` takes an attempt that was never started.
                    NativeLaunchResult::NotStarted => return Err(Error::InvalidRequest),
                };
                let time = unix_millis().ok_or(Error::Internal)?;
                let changed = tx.execute(
                    "UPDATE launch_attempts SET state=CASE ?2
                        WHEN 'confirmed' THEN CASE WHEN run_id IS NULL OR (provider='codex' AND native_turn_id IS NULL)
                           THEN 'uncertain' ELSE 'confirmed' END
                        WHEN 'rejected' THEN CASE WHEN native_id IS NULL THEN 'rejected' ELSE 'uncertain' END
                        WHEN 'never-started' THEN CASE WHEN native_turn_id IS NULL THEN 'rejected' ELSE 'uncertain' END
                        ELSE 'uncertain' END,
                        -- A conversation the review never reached stays registered as a run of
                        -- the review, as one the person opened would, and the attempt lets go of it.
                        native_id=CASE WHEN ?2='never-started' AND native_turn_id IS NULL THEN NULL ELSE native_id END,
                        profile=CASE WHEN ?2='never-started' AND native_turn_id IS NULL THEN NULL ELSE profile END,
                        native_job_id=CASE WHEN ?2='never-started' AND native_turn_id IS NULL THEN NULL ELSE native_job_id END,
                        run_id=CASE WHEN ?2='never-started' AND native_turn_id IS NULL THEN NULL ELSE run_id END,
                        session_key=CASE WHEN ?2='never-started' AND native_turn_id IS NULL THEN NULL ELSE session_key END,
                        updated_at_ms=max(updated_at_ms,?3)
                     WHERE id=?1 AND (state='pending' OR (state='uncertain' AND ?2 IN ('confirmed','never-started')))",
                    params![id.to_string(), state, time],
                )?;
                let value = receipt_by_id(tx, &id)?;
                if changed != 0 {
                    crate::sqlite::ledger::passes::open_for_launch(tx, id.as_str(), time)?;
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
                         WHERE id=?1 AND state='pending' AND native_id IS NULL AND run_id IS NULL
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
            let actors = queue::ACTORS.map(|actor| actor_key(&actor()));
            self.store().write(move |tx| {
                let time = unix_millis().ok_or(Error::Internal)?;
                // No launch outlives the process. One that never reached the host is rejected,
                // so its review can be launched again: a Codex review's first turn is sent only
                // once its run is registered, and a Claude job starts only once its locator is
                // saved. Any other may have started and is left for the host to settle. The
                // review passes that name an attempt belong to its run, which one that never
                // reached the host has none of.
                const NEVER_REACHED: &str = "state='pending' AND native_turn_id IS NULL
                    AND run_id IS NULL
                    AND (provider='codex' OR json_extract(invocation,'$.claude') IS NULL)";
                const QUEUED: &str = "EXISTS (SELECT 1 FROM launch_queue q
                    WHERE q.actor=launch_attempts.actor AND q.submission_id=launch_attempts.submission_id)";
                // One still saved in line loses its attempt instead and stays in line, so the
                // next start enters it again as if it never had a slot.
                let withdrawn = tx.execute(
                    &format!("DELETE FROM launch_attempts WHERE {NEVER_REACHED} AND {QUEUED}"),
                    [],
                )?;
                let rejected = tx.execute(
                    &format!(
                        "UPDATE launch_attempts SET state='rejected',native_id=NULL,profile=NULL,
                           native_job_id=NULL,updated_at_ms=max(updated_at_ms,?1)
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
        Box::pin(queue::enter(self, actor, request))
    }

    fn cancel_queued_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<QueuedCancel, Error>> {
        Box::pin(queue::cancel(self, actor, submission))
    }

    fn dequeue_launch(
        &self,
        actor: Actor,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(queue::leave(self, actor, submission))
    }

    fn queued_launches(&self) -> BoxFuture<'_, Result<Vec<QueuedLaunch>, Error>> {
        Box::pin(queue::list(self))
    }

    fn launch_record(
        &self,
        actor: Actor,
        review: Option<ReviewId>,
        submission: SubmissionId,
    ) -> BoxFuture<'_, Result<LaunchRecord, Error>> {
        Box::pin(queue::record(self, actor, review, submission))
    }
}

struct Bound {
    review: ReviewId,
    settings: Revision,
}

fn register_bound(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    id: &DeliveryId,
    bound: Bound,
    proof: HostProof,
) -> Result<LeadTarget, Error> {
    let found = tx.query_row(
        "SELECT run_id FROM launch_attempts WHERE id=?1",
        [id.as_str()],
        |row| row.get::<_, Option<String>>(0),
    )?;
    if let Some(run) = found {
        return lead_for_run(tx, &parse(&run)?)?
            .filter(|target| {
                target.binding() == &proof.binding && target.review_id() == &bound.review
            })
            .ok_or(Error::Conflict);
    }
    let native = proof.binding.identity();
    let source = source_for_review(tx, &bound.review)?;
    let session_key = native
        .provider()
        .session_key(native.native_id())
        .map_err(|_| Error::Internal)?;
    let registered = crate::sqlite::hosts::register(
        tx,
        actor,
        RegisterLead {
            expected_settings: bound.settings,
            review: source,
            provider: native.provider(),
            profile: native.profile().clone(),
            native_id: native.native_id().clone(),
            session_key,
            cwd: proof.binding.cwd().clone(),
            native_source: proof.source,
            activity: proof.activity,
            metadata: proof.metadata,
        },
    )?
    .value;
    if registered.review_id() != &bound.review {
        return Err(Error::Conflict);
    }
    let changed = tx.execute(
        "UPDATE launch_attempts SET run_id=?2,session_key=?3,updated_at_ms=max(updated_at_ms,?4)
         WHERE id=?1 AND state IN ('pending','uncertain')",
        params![
            id.as_str(),
            registered.run_id().as_str(),
            registered.session_key().as_str(),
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
         JOIN configured_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE a.id=?1 AND a.actor=?2 AND a.state='pending' AND r.state='open' AND r.head_sha=a.source_sha",
    )?;
    let mut rows = query.query(params![id.to_string(), actor_key(actor).as_slice()])?;
    let row = rows.next()?.ok_or(Error::StaleRevision)?;
    let review = parse(text(row, 0)?)?;
    authorize(db, actor, &review)?;
    let settings = Revision::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?;
    if settings_revision(db)? != settings {
        return Err(Error::StaleRevision);
    }
    Ok(Bound { review, settings })
}

fn previous(
    db: &Connection,
    actor: &Actor,
    review: Option<&ReviewId>,
    submission: &SubmissionId,
    digest: Option<[u8; 32]>,
) -> Result<Option<Snapshot<LaunchReceipt>>, Error> {
    if let Some(review) = review {
        authorize(db, actor, review)?;
    }
    let query = format!(
        "SELECT {RECEIPT}, request_digest FROM launch_attempts WHERE actor=?1 AND submission_id=?2"
    );
    let mut query = db.prepare_cached(&query)?;
    let mut rows = query.query(params![actor_key(actor).as_slice(), submission.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let value = receipt(row)?;
    let saved: Vec<u8> = row.get("request_digest")?;
    authorize(db, actor, &value.review)?;
    if review.is_some_and(|review| review != &value.review)
        || digest.is_some_and(|digest| saved != digest)
    {
        return Err(if digest.is_some() {
            Error::Conflict
        } else {
            Error::NotFound
        });
    }
    Ok(Some(snapshot(db, value)?))
}

fn authorize(db: &Connection, actor: &Actor, review: &ReviewId) -> Result<(), Error> {
    if matches!(actor.scope(), ActorScope::NativeSession(_)) {
        return Err(Error::Forbidden);
    }
    let identity = identity_for_review(db, review)?;
    allow_review(db, scope(db, actor)?, review, &identity)
}

fn receipt(row: &Row<'_>) -> Result<LaunchReceipt, Error> {
    let optional = |column| row.get::<_, Option<String>>(column);
    let provider = crate::sqlite::queue::provider(text(row, 9)?)?;
    let native: Option<AgentSessionId> = optional(5)?.map(|value| parse(&value)).transpose()?;
    let job = optional(10)?;
    let claude = if provider == HostProvider::Claude {
        let encoded: Option<String> = row.get("claude_locator")?;
        let stored: Option<StoredClaudeLocator> = encoded
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| Error::Internal)?;
        let profile: Option<Vec<u8>> = row.get("profile")?;
        let (profile, name, acknowledged) = match stored {
            Some(stored) => (Some(stored.profile), Some(stored.name), stored.job),
            None => (profile, None, None),
        };
        profile
            .map(|profile| {
                Ok::<_, Error>(ClaudeLaunchLocator {
                    profile: path(profile)?,
                    checkout: path(row.get("checkout")?)?,
                    name,
                    native: native.clone(),
                    job: job.clone().or(acknowledged),
                })
            })
            .transpose()?
    } else {
        None
    };
    let job = job.or_else(|| claude.as_ref().and_then(|locator| locator.job.clone()));
    Ok(LaunchReceipt {
        id: parse(text(row, 8)?)?,
        review: parse(text(row, 0)?)?,
        submission: parse(text(row, 1)?)?,
        state: match text(row, 2)? {
            "pending" => LaunchState::Pending,
            "confirmed" => LaunchState::Confirmed,
            "uncertain" => LaunchState::Uncertain,
            "rejected" => LaunchState::Rejected,
            _ => return Err(Error::Internal),
        },
        run: optional(3)?.map(|value| parse(&value)).transpose()?,
        session: optional(4)?.map(|value| parse(&value)).transpose()?,
        native,
        provider,
        job,
        claude,
        observed_input: match (optional(11)?, optional(12)?) {
            (Some(turn), Some(entry)) => Some(ObservedInput {
                turn_id: parse(&turn)?,
                entry_id: parse(&entry)?,
            }),
            (None, None) => None,
            _ => return Err(Error::Internal),
        },
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    })
}

fn receipt_by_id(db: &Connection, id: &DeliveryId) -> Result<LaunchReceipt, Error> {
    let query = format!("SELECT {RECEIPT} FROM launch_attempts WHERE id=?1");
    let mut query = db.prepare_cached(&query)?;
    let mut rows = query.query([id.as_str()])?;
    receipt(rows.next()?.ok_or(Error::NotFound)?)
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
        claude: None,
    })
    .map_err(|_| Error::Internal)?;
    if encoded.len() > 153600 {
        return Err(Error::PayloadTooLarge);
    }
    Ok(encoded)
}

pub(crate) fn request_evidence(
    db: &Connection,
    run: &RunId,
) -> Result<Option<crate::launch::RequestEvidence>, Error> {
    use crate::launch::{RequestEvidence, RequestInput, RequestInputSlot};
    let mut query = db.prepare_cached(
        "SELECT requested_model, requested_effort, skill_name, input_slot,
                native_turn_id, native_entry_id, source_generation
         FROM run_request_evidence WHERE run_id=?1",
    )?;
    let mut rows = query.query([run.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let input = match row.get::<_, Option<String>>(3)? {
        Some(slot) => Some(RequestInput {
            slot: match slot.as_str() {
                "review_request" => RequestInputSlot::ReviewRequest,
                "skill_arguments" => RequestInputSlot::SkillArguments,
                _ => return Err(Error::Internal),
            },
            turn: parse(text(row, 4)?)?,
            entry: parse(text(row, 5)?)?,
            generation: row.get(6)?,
        }),
        None => None,
    };
    Ok(Some(RequestEvidence {
        requested_model: row.get(0)?,
        requested_effort: row.get(1)?,
        skill_name: row.get(2)?,
        input,
    }))
}

pub(crate) fn run_launch_details(
    db: &Connection,
    run: &RunId,
) -> Result<Option<LaunchDetails>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT source_sha,state,invocation,requested_model,requested_effort,observed_model,observed_effort
         FROM launch_attempts WHERE run_id=?1"
    )?;
    let mut rows = statement.query([run.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let selection: StoredSelection =
        serde_json::from_str(text(row, 2)?).map_err(|_| Error::Internal)?;
    let value = LaunchDetails {
        source: parse(text(row, 0)?)?,
        state: match text(row, 1)? {
            "pending" => LaunchState::Pending,
            "confirmed" => LaunchState::Confirmed,
            "rejected" => LaunchState::Rejected,
            "uncertain" => LaunchState::Uncertain,
            _ => return Err(Error::Internal),
        },
        invocation: match selection.invocation {
            StoredInvocation::Custom { prompt } => Invocation::Custom { prompt },
            StoredInvocation::Skill { path, name, args } => Invocation::Skill {
                skill: crate::settings::scope::NativeSkill {
                    name,
                    path: AbsolutePath::from_canonical(path).map_err(|_| Error::Internal)?,
                },
                args,
            },
        },
        context: selection.context,
        requested_model: row.get(3)?,
        requested_effort: row.get(4)?,
        observed_model: row.get(5)?,
        observed_effort: row.get(6)?,
    };
    Ok(Some(value))
}
