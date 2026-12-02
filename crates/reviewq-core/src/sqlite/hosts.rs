//! Exact lead registration, scoped admissions, and fenced delivery outcomes.

use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, RunId, SessionKey, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::Core;
use crate::Error;
use crate::access::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::hosts::identity::{
    HostProvider, LeadTarget, NativeBinding, NativeIdentity, SessionTarget,
};
use crate::hosts::{
    DeliveryClaim, DeliveryObservation, DeliveryReceipt, DeliveryRecoveryCursor, HostActivity,
    HostPhase, LeadStore, MAX_RECOVERY_LIMIT, MessageReplay, RecoverableDelivery,
    RecoverableDeliveryState, RegisterLead, SubmitMessage,
};
use crate::sqlite::queue::{identity_for_review, lead_for_run, parse, save_review};
use crate::sqlite::workspace::{advance_queue, allow_review, configured, provider_label, scope};

pub(crate) mod children;
pub(crate) mod claude;
mod delivery;
pub(crate) use delivery::{admit_workflow, unresolved_workflow_input};
mod messages;
pub(crate) mod metadata;
pub(crate) mod questions;
pub(crate) mod recovery;

impl Core {
    /// Reopens claims left by the previous exclusive profile owner: read-only reconciliation
    /// for an attempt that may have reached the host, and a new dispatch for one that provably
    /// did not. Answers it left reserved become uncertain.
    pub async fn recover_delivery_claims(&self) -> Result<(), Error> {
        self.store().write(|tx| {
            tx.execute("UPDATE managed_interrupts SET state='uncertain' WHERE state='reserved'",[])?;
            // No answer is still being sent after a restart. One left reserved may have been
            // sent, and a question the host still shows waiting takes a new answer in its place.
            tx.execute(
                "UPDATE question_attempts SET state='uncertain',updated_at_ms=max(updated_at_ms,?1)
                 WHERE state='submitting'",
                [unix_millis().ok_or(Error::Internal)?],
            )?;
            let recovered = tx.execute(
                "UPDATE outbox SET due_at_ms=min(due_at_ms, ?1), claim_kind=NULL
                 WHERE claim_kind IS NOT NULL AND delivery_id NOT IN (SELECT delivery_id FROM claude_deliveries WHERE finished_kind IS NULL)",
                [unix_millis().ok_or(Error::Internal)?],
            )?;
            if recovered > 0 {
                tx.touch(crate::hosts::DELIVERY);
            }
            Ok(())
        })
        .await
    }
}

impl LeadStore for Core {
    fn register_lead(
        &self,
        actor: Actor,
        input: RegisterLead,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| register(tx, actor, input))
                .await
        })
    }

    fn lookup_lead(
        &self,
        actor: Actor,
        run_id: RunId,
        session_key: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<LeadTarget>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    let target = lead_for_run(tx, &run_id)?.ok_or(Error::NotFound)?;
                    if target.session_key() != &session_key {
                        return Err(Error::NotFound);
                    }
                    allow_target(tx, &actor, &target)?;
                    snapshot(tx, target)
                })
                .await
        })
    }

    fn admit_message(
        &self,
        actor: Actor,
        input: SubmitMessage,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::admit(tx, actor, input))
                .await
        })
    }

    fn replay_message(
        &self,
        actor: Actor,
        input: MessageReplay,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DeliveryReceipt>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| delivery::replay(db, actor, input))
                .await
        })
    }

    fn lookup_native_lead(
        &self,
        binding: NativeBinding,
    ) -> BoxFuture<'_, Result<Snapshot<Option<LeadTarget>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    let target = native_lead(tx, binding.identity())?;
                    if let Some(target) = &target {
                        if target.binding() != &binding {
                            return Err(Error::Forbidden);
                        }
                        allow_target(
                            tx,
                            &Actor::native_session(binding.identity().clone()),
                            target,
                        )?;
                    }
                    snapshot(tx, target)
                })
                .await
        })
    }

    fn read_receipt(
        &self,
        actor: Actor,
        target: SessionTarget,
        submission_id: SubmissionId,
    ) -> BoxFuture<'_, Result<Snapshot<DeliveryReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| delivery::read_receipt(tx, actor, target, submission_id))
                .await
        })
    }

    fn recoverable_deliveries(
        &self,
        provider: HostProvider,
        after: Option<DeliveryRecoveryCursor>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Vec<RecoverableDelivery>, Error>> {
        Box::pin(async move {
            if !(1..=MAX_RECOVERY_LIMIT).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            self.store()
                .read(move |tx| delivery::recoverable(tx, provider, after, limit))
                .await
        })
    }

    fn next_delivery_due(
        &self,
        provider: HostProvider,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| delivery::next_due(tx, provider))
                .await
        })
    }

    fn claim_delivery(
        &self,
        delivery_id: DeliveryId,
        expected_state: RecoverableDeliveryState,
    ) -> BoxFuture<'_, Result<Option<DeliveryClaim>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::claim(tx, delivery_id, expected_state))
                .await
        })
    }

    fn authorize_dispatch(&self, claim: DeliveryClaim) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    delivery::authorize_dispatch(tx, claim.clone())?;
                    delivery::mark_sent(tx, &claim)
                })
                .await
        })
    }

    fn authorize_followup_dispatch(
        &self,
        claim: DeliveryClaim,
        pending_threads: Vec<AgentSessionId>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    delivery::authorize_followup_dispatch(tx, claim.clone(), pending_threads)?;
                    delivery::mark_sent(tx, &claim)
                })
                .await
        })
    }

    fn workflow_requirements(
        &self,
        claim: &DeliveryClaim,
    ) -> BoxFuture<'_, Result<crate::workflow::WorkflowRequirements, Error>> {
        let claim = claim.clone();
        Box::pin(async move {
            self.store()
                .read(move |db| delivery::workflow_requirements(db, claim))
                .await
        })
    }

    fn finish_delivery(
        &self,
        claim: DeliveryClaim,
        observation: DeliveryObservation,
    ) -> BoxFuture<'_, Result<DeliveryReceipt, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| delivery::finish(tx, claim, observation))
                .await
        })
    }
}

pub(crate) fn register(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    input: RegisterLead,
) -> Result<Snapshot<LeadTarget>, Error> {
    if crate::sqlite::workspace::settings_revision(tx)? != input.expected_settings {
        return Err(Error::StaleRevision);
    }
    let identity = NativeIdentity::new(input.provider, input.profile, input.native_id);
    let binding = NativeBinding::new(identity, input.cwd);
    match actor.scope() {
        ActorScope::LocalOperator => {}
        ActorScope::Agent => {
            if !configured(tx, &input.review.identity)? {
                return Err(Error::NotFound);
            }
        }
        ActorScope::NativeSession(native) => {
            if native != binding.identity() || !configured(tx, &input.review.identity)? {
                return Err(Error::Forbidden);
            }
        }
    }

    let native = binding.identity();
    let metadata_update = match native.provider() {
        HostProvider::Codex => metadata::MetadataUpdate::Full,
        HostProvider::Claude => metadata::MetadataUpdate::Partial,
    };
    if let Some(target) = native_lead(tx, native)? {
        if target.binding() != &binding
            || identity_for_review(tx, target.review_id())? != input.review.identity
        {
            return Err(Error::Conflict);
        }
        if let Some(source) = &input.native_source {
            tx.execute(
                "UPDATE sessions SET source_path=?2 WHERE session_key=?1 AND source_path IS NOT ?2",
                params![target.session_key().as_str(), bytes(source)],
            )?;
        }
        let metadata_changed = metadata::record(
            tx,
            target.session_key().as_str(),
            &input.metadata,
            metadata_update,
        )?;
        if metadata_changed {
            crate::events::record(
                tx,
                &[
                    ResourceKey::Queue,
                    ResourceKey::Run(Some(target.run_id().clone())),
                ],
            )?;
        }
        if let Some(activity) = input.activity {
            let (phase, questions) = activity_columns(Some(activity));
            if record_activity(tx, target.session_key().as_str(), phase, questions)? {
                advance_queue(tx)?;
                crate::events::record(
                    tx,
                    &[
                        ResourceKey::Queue,
                        ResourceKey::Run(Some(target.run_id().clone())),
                    ],
                )?;
            }
        }
        return snapshot(tx, target);
    }

    let session_key_used = tx
        .query_row(
            "SELECT 1 FROM sessions WHERE session_key=?1",
            [input.session_key.as_str()],
            row_exists,
        )
        .optional()?
        .is_some();
    if session_key_used {
        return Err(Error::Conflict);
    }

    let (review_id, _) = save_review(tx, &input.review, false)?;
    let run_id: RunId = parse(&Uuid::new_v4().to_string())?;
    tx.execute(
        "INSERT INTO runs(run_id, review_id, lead_session_key, started_at_ms) VALUES (?1, ?2, ?3, ?4)",
        params![run_id.as_str(), review_id.as_str(), input.session_key.as_str(), unix_millis().ok_or(Error::Internal)?],
    )?;
    let (phase, questions) = activity_columns(input.activity);
    tx.execute(
        "INSERT INTO sessions(session_key, run_id, provider, profile, native_id, cwd, source_path, host_activity, host_questions)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            input.session_key.as_str(),
            run_id.as_str(),
            provider_label(native.provider()),
            bytes(native.profile()),
            native.native_id().as_str(),
            bytes(binding.cwd()),
            input.native_source.as_ref().map(bytes), phase, questions
        ],
    )?;
    metadata::record(
        tx,
        input.session_key.as_str(),
        &input.metadata,
        metadata_update,
    )?;
    advance_queue(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Review(Some(review_id.clone())),
            ResourceKey::Run(Some(run_id.clone())),
            ResourceKey::Session(Some(input.session_key.clone())),
        ],
    )?;
    let target = LeadTarget::new(
        SessionTarget::new(review_id, run_id, input.session_key),
        binding,
    );
    snapshot(tx, target)
}

fn native_lead(tx: &Connection, identity: &NativeIdentity) -> Result<Option<LeadTarget>, Error> {
    let existing = tx.query_row(
        "SELECT run_id,parent_session_key FROM sessions WHERE provider=?1 AND profile=?2 AND native_id=?3",
        params![provider_label(identity.provider()), bytes(identity.profile()), identity.native_id().as_str()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
    ).optional()?;
    let Some((run, parent)) = existing else {
        return Ok(None);
    };
    if parent.is_some() {
        return Err(Error::Conflict);
    }
    let target = lead_for_run(tx, &parse(&run)?)?.ok_or(Error::Conflict)?;
    Ok(Some(target))
}

fn bytes(path: &reviewq_utils::fs::AbsolutePath) -> &[u8] {
    path.as_path().as_os_str().as_bytes()
}

fn row_exists(_: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
    Ok(())
}

fn allow_target(connection: &Connection, actor: &Actor, target: &LeadTarget) -> Result<(), Error> {
    let access = scope(connection, actor)?;
    let source = identity_for_review(connection, target.review_id())?;
    allow_review(connection, access, target.review_id(), &source)?;
    if let ActorScope::NativeSession(identity) = actor.scope()
        && identity != target.binding().identity()
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Stores a session's observed activity and returns whether it changed. When the session is
/// its run's lead and becomes working or blocked from anything else, it started a turn: the
/// run's open pass records that its lead started and a held pass reopens. Moving between
/// working and blocked is the same turn continuing. A lead that becomes failed has started the
/// pass too, without reopening a hold.
pub(crate) fn record_activity(
    db: &Connection,
    session: &str,
    phase: Option<&str>,
    questions: bool,
) -> Result<bool, Error> {
    let before = db
        .prepare_cached(
            "SELECT s.run_id, s.host_activity, r.lead_session_key IS s.session_key
             FROM sessions s LEFT JOIN runs r ON r.run_id=s.run_id
             WHERE s.session_key=?1 AND (s.host_activity,s.host_questions) IS DISTINCT FROM (?2,?3)",
        )?
        .query_row(params![session, phase, questions], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .optional()?;
    let Some((run, previous, lead)) = before else {
        return Ok(false);
    };
    db.prepare_cached(
        "UPDATE sessions SET host_activity=?2,host_questions=?3 WHERE session_key=?1",
    )?
    .execute(params![session, phase, questions])?;
    if lead {
        let in_turn = |phase: Option<&str>| matches!(phase, Some("working" | "blocked"));
        if in_turn(phase) && !in_turn(previous.as_deref()) {
            crate::sqlite::ledger::passes::lead_started(
                db,
                &run,
                unix_millis().ok_or(Error::Internal)?,
            )?;
        } else if phase == Some("failed") {
            crate::sqlite::ledger::passes::mark_started(
                db,
                &run,
                unix_millis().ok_or(Error::Internal)?,
            )?;
        }
    }
    Ok(true)
}

pub(crate) fn activity_columns(activity: Option<HostActivity>) -> (Option<&'static str>, bool) {
    let Some(value) = activity else {
        return (None, false);
    };
    let phase = match value.phase {
        HostPhase::Idle => "idle",
        HostPhase::Working => "working",
        HostPhase::Blocked => "blocked",
        HostPhase::Failed => "failed",
    };
    (Some(phase), value.has_questions)
}
