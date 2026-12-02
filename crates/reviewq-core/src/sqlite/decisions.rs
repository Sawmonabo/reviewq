//! Exact source and revision checks for local decisions.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::decisions::Disposition;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{GitSha, NotificationId, ReviewId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::Core;
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::decisions::{
    Decision, DecisionOperation, DecisionRequest, DecisionResult, DecisionStore, Frontier,
    TerminalDecision, current, decode, mark_handled,
};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::notifications::{publish, withdraw};
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::receipts::{record_receipt, verify_replay};
use crate::rows::{parse, text};
use crate::settings;
use crate::sqlite::queue::{identity_for_review, save_observations, source_for_review};
use crate::sqlite::reports::failures::unresolved_alerts;
use crate::sqlite::workspace::{advance_queue, allow_review, configured, scope};

impl DecisionStore for Core {
    fn terminal_decision_replay(
        &self,
        actor: Actor,
        input: TerminalDecision,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DecisionResult>>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .read(move |db| {
                    let key = actor.key();
                    let digest =
                        terminal_digest(&input.target, &input.source_sha, input.disposition);
                    let operation = DecisionOperation::Terminal.as_str();
                    if !verify_replay(db, &key, operation, &input.submission, &digest)? {
                        return Ok(None);
                    }
                    let result = read_receipt(db, &key, operation, &input.submission)?;
                    authorized(db, &actor, &result.review)?;
                    Ok(Some(snapshot(db, result)?))
                })
                .await
        })
    }

    fn read_decision_replay(
        &self,
        actor: Actor,
        input: DecisionRequest,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DecisionResult>>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    authorized(db, &actor, &input.review)?;
                    replay(db, &actor, &input)?
                        .map(|value| snapshot(db, value))
                        .transpose()
                })
                .await
        })
    }

    fn decision_source(
        &self,
        actor: Actor,
        review: ReviewId,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    let identity = authorized(db, &actor, &review)?;
                    if !configured(db, &identity)? {
                        return Err(Error::Unavailable);
                    }
                    source_for_review(db, &review)
                })
                .await
        })
    }

    fn commit_decision(
        &self,
        actor: Actor,
        input: DecisionRequest,
        prior: ReviewSource,
        observed: ReviewSource,
        checkpoint: Option<Frontier>,
    ) -> BoxFuture<'_, Result<Snapshot<DecisionResult>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    let db = &**tx;
                    let current_identity = authorized(db, &actor, &input.review)?;
                    if let Some(previous) = replay(db, &actor, &input)? {
                        return snapshot(db, previous);
                    }
                    if current_identity != prior.identity
                        || current_identity != observed.identity
                        || !configured(db, &current_identity)?
                        || settings::revision(db)? != input.expected_settings
                    {
                        return Err(Error::StaleRevision);
                    }
                    if input.checkpoint_id.is_some() != checkpoint.is_some()
                        || (checkpoint.is_none() && input.disposition.is_none())
                        || (input.terminal_target.is_some()
                            && (checkpoint.is_some()
                                || input.disposition.is_none()
                                || !matches!(actor.scope(), ActorScope::LocalOperator)))
                    {
                        return Err(Error::InvalidRequest);
                    }
                    let source = source_for_review(db, &input.review)?;
                    if observed.head_sha != input.source_sha
                        || observed.state != MergeRequestState::Open
                        || (source != prior && source != observed)
                        || (observed.updated_at_ms < source.updated_at_ms
                            && observed.head_sha != source.head_sha)
                    {
                        return Err(Error::StaleRevision);
                    }
                    let mut outcome = current(db, &input.review)?;
                    if outcome.revision != input.expected_revision {
                        return Err(Error::StaleRevision);
                    }
                    save_observations(tx, std::slice::from_ref(&observed))?;
                    let db = &**tx;
                    outcome.revision = outcome.revision.checked_add(1).ok_or(Error::Internal)?;
                    if let Some(disposition) = input.disposition {
                        outcome.disposition = Some(disposition);
                        let covered = disposition != Disposition::NeedsReview;
                        outcome.reviewed_sha = covered.then(|| input.source_sha.clone());
                        outcome.reviewed_at_ms = covered
                            .then(|| unix_millis().ok_or(Error::Internal))
                            .transpose()?;
                    }
                    if let Some(frontier) = checkpoint {
                        mark_handled(db, &input.review, frontier)?;
                    }
                    record(tx, &actor, &input, &outcome)?;
                    let withdrawn = withdraw(db, answered_alerts(db, &input)?)?;
                    advance_queue(db)?;
                    publish(tx, &withdrawn)?;
                    crate::events::record(
                        tx,
                        &[
                            ResourceKey::Review(Some(input.review.clone())),
                            ResourceKey::Queue,
                        ],
                    )?;
                    snapshot(
                        tx,
                        DecisionResult {
                            review: input.review,
                            decision: outcome,
                            checkpoint_id: input.checkpoint_id,
                        },
                    )
                })
                .await
        })
    }
}

/// The failure alerts a decision answers. Review complete and Waiting on author end the
/// review's need for attention, which answers the unresolved failures of its earlier runs. The
/// newest run's unresolved failure still outranks every decision in the review's stage, so its
/// alert stays until a publish or the merge request's end resolves it. Clearing the record and
/// Follow-up handled answer none.
fn answered_alerts(db: &Connection, input: &DecisionRequest) -> Result<Vec<NotificationId>, Error> {
    if !matches!(
        input.disposition,
        Some(Disposition::Reviewed | Disposition::WaitingAuthor)
    ) {
        return Ok(Vec::new());
    }
    let newest: Option<String> = db
        .prepare_cached(
            "SELECT run_id FROM runs WHERE review_id=?1
             ORDER BY started_at_ms DESC, run_id DESC LIMIT 1",
        )?
        .query_row([input.review.as_str()], |row| row.get(0))
        .optional()?;
    match newest {
        Some(run) => unresolved_alerts(db, &input.review, Some(&run)),
        None => Ok(Vec::new()),
    }
}

fn authorized(db: &Connection, actor: &Actor, review: &ReviewId) -> Result<MrIdentity, Error> {
    if matches!(actor.scope(), ActorScope::AgentSession(_)) {
        return Err(Error::Forbidden);
    }
    let access = scope(db, actor)?;
    let identity = identity_for_review(db, review)?;
    allow_review(db, access, review, &identity)?;
    Ok(identity)
}

fn operation(input: &DecisionRequest) -> &'static str {
    if input.terminal_target.is_some() {
        DecisionOperation::Terminal.as_str()
    } else if input.disposition.is_some() {
        DecisionOperation::Decision.as_str()
    } else {
        DecisionOperation::Checkpoint.as_str()
    }
}

fn digest(input: &DecisionRequest) -> [u8; 32] {
    if let (Some(target), Some(disposition)) = (&input.terminal_target, input.disposition) {
        return terminal_digest(target, &input.source_sha, disposition);
    }
    let mut digest = Sha256::new();
    update_framed(&mut digest, input.review.as_str().as_bytes());
    update_framed(&mut digest, input.source_sha.as_str().as_bytes());
    update_framed(&mut digest, operation(input).as_bytes());
    update_framed(
        &mut digest,
        input.checkpoint_id.as_deref().unwrap_or("").as_bytes(),
    );
    if let Some(choice) = input.disposition {
        update_framed(&mut digest, choice.to_string().as_bytes());
    }
    digest.update(input.expected_revision.get().to_be_bytes());
    digest.update(input.expected_settings.get().to_be_bytes());
    digest.finalize().into()
}

fn terminal_digest(target: &str, sha: &GitSha, disposition: Disposition) -> [u8; 32] {
    let mut digest = Sha256::new();
    update_framed(&mut digest, target.as_bytes());
    update_framed(&mut digest, sha.as_str().as_bytes());
    update_framed(&mut digest, disposition.to_string().as_bytes());
    digest.finalize().into()
}

fn replay(
    db: &Connection,
    actor: &Actor,
    input: &DecisionRequest,
) -> Result<Option<DecisionResult>, Error> {
    let key = actor.key();
    if !verify_replay(
        db,
        &key,
        operation(input),
        &input.submission,
        &digest(input),
    )? {
        return Ok(None);
    }
    Ok(Some(read_receipt(
        db,
        &key,
        operation(input),
        &input.submission,
    )?))
}

fn read_receipt(
    db: &Connection,
    key: &[u8; 32],
    operation: &str,
    submission: &SubmissionId,
) -> Result<DecisionResult, Error> {
    let mut statement = db.prepare_cached(
        "SELECT review_id, revision, disposition, reviewed_sha, reviewed_at_ms, checkpoint_id
         FROM review_decision_receipts WHERE actor_key=?1 AND operation=?2 AND submission_id=?3",
    )?;
    let mut rows = statement.query(params![key.as_slice(), operation, submission.as_str()])?;
    let row = rows.next()?.ok_or(Error::Internal)?;
    Ok(DecisionResult {
        review: parse(text(row, 0)?)?,
        decision: decode(row, 1)?,
        checkpoint_id: row.get(5)?,
    })
}

fn record(
    tx: &WriteTransaction<'_>,
    actor: &Actor,
    input: &DecisionRequest,
    next: &Decision,
) -> Result<(), Error> {
    let key = record_receipt(
        tx,
        actor,
        operation(input),
        &input.submission,
        &digest(input),
    )?;
    let disposition = next.disposition.map(|value| value.to_string());
    let reviewed_sha = next.reviewed_sha.as_ref().map(|value| value.as_str());
    tx.execute(
        "INSERT INTO review_decisions(review_id, revision, disposition, reviewed_sha, reviewed_at_ms)
         VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(review_id) DO UPDATE SET revision=excluded.revision,
            disposition=excluded.disposition, reviewed_sha=excluded.reviewed_sha, reviewed_at_ms=excluded.reviewed_at_ms",
        params![input.review.as_str(), next.revision.as_sqlite_integer(), disposition, reviewed_sha, next.reviewed_at_ms],
    )?;
    tx.execute(
        "INSERT INTO review_decision_receipts(actor_key, operation, submission_id, review_id,
              revision, disposition, reviewed_sha, reviewed_at_ms, checkpoint_id)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            key.as_slice(),
            operation(input),
            input.submission.as_str(),
            input.review.as_str(),
            next.revision.as_sqlite_integer(),
            disposition,
            reviewed_sha,
            next.reviewed_at_ms,
            input.checkpoint_id
        ],
    )?;
    Ok(())
}
