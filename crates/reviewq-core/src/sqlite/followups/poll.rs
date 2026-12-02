use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::{observations, revision};
use crate::Core;
use crate::Error;
use crate::followups::{FollowupObservationStore, MonitoredReview, TrackedReview};
use crate::providers::git_hosting::provider::{DiscoveryEvidence, WorkflowSnapshot};
use crate::rows::{parse, text};
use crate::settings;
use crate::sqlite::notifications::{gitlab, publish};
use crate::sqlite::queue::{identity_for_review, save_observations};
use crate::sqlite::workspace::{advance_queue, configured};

const ACTIVE: &str = "
   m.binding_verified=1 AND m.state='enabled' AND m.run_id IS NOT NULL
       AND coalesce(m.policy_override, (SELECT automatic FROM followup_preferences WHERE singleton=1), 0)=1
       AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)";

const ASSIGNED_RUN: &str = "coalesce(
    (SELECT x.run_id FROM runs x JOIN report_heads h USING(run_id)
      JOIN report_versions v USING(run_id,receipt_id)
      WHERE x.review_id=r.review_id
      ORDER BY v.published_at_ms DESC,v.receipt_id DESC LIMIT 1),
    (SELECT min(x.run_id) FROM runs x WHERE x.review_id=r.review_id HAVING count(*)=1))";
const DISCOVERY_REFRESH_MS: i64 = 5 * 60 * 1000;
const DISCOVERY_RETRY_MS: i64 = 60 * 1000;
const OWNED: &str = "(m.review_id IS NOT NULL OR EXISTS(SELECT 1 FROM retained_reviews x WHERE x.review_id=r.review_id))";

impl FollowupObservationStore for Core {
    fn tracked_reviews(
        &self,
        after: Option<ReviewId>,
        limit: u16,
    ) -> BoxFuture<'_, Result<Vec<TrackedReview>, Error>> {
        Box::pin(async move {
            if !(1..=32).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            self.store().read(move |db| list(db, after, limit)).await
        })
    }

    fn record_monitor_unavailable(
        &self,
        target: MonitoredReview,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            if target.generation.as_sqlite_integer() == 0 {
                return Ok(());
            }
            self.store()
                .write(move |tx| {
                    active(tx, &target)?;
                    hold(
                        tx,
                        &target.review,
                        unix_millis().ok_or(Error::Internal)?,
                        "followup_source_unavailable",
                    )
                })
                .await
        })
    }

    fn record_workflow_observation(
        &self,
        target: TrackedReview,
        observation: WorkflowSnapshot,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record(tx, target, observation))
                .await
        })
    }

    fn record_discovery_evidence(
        &self,
        target: TrackedReview,
        observation: Option<DiscoveryEvidence>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_discovery(tx, target, observation))
                .await
        })
    }
}

fn list(db: &Connection, after: Option<ReviewId>, limit: u16) -> Result<Vec<TrackedReview>, Error> {
    let settings = settings::revision(db)?;
    let observed_before = EventCursor::try_from(head(db)?).map_err(|_| Error::Internal)?;
    let sql = format!(
        "SELECT r.review_id,
           CASE WHEN {ACTIVE} THEN m.run_id
                WHEN m.review_id IS NULL AND (SELECT automatic FROM followup_preferences WHERE singleton=1)=1
                    THEN {ASSIGNED_RUN} END,
           CASE WHEN {ACTIVE} THEN m.generation ELSE 0 END,
           CASE WHEN NOT {OWNED} THEN r.head_sha END
         FROM reviews r LEFT JOIN followup_monitors m USING(review_id)
         WHERE r.review_id>?1 AND (r.state='open' OR m.state='enabled')
           AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)
           AND ({OWNED}
                OR (EXISTS(SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
                  AND NOT EXISTS(SELECT 1 FROM review_discovery_due s WHERE s.review_id=r.review_id
                    AND s.settings_revision=?3 AND s.source_sha=r.head_sha AND s.next_due_at_ms>?4)))
         ORDER BY r.review_id LIMIT ?2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![
        after.as_ref().map_or("", |id| id.as_str()),
        limit,
        settings.as_sqlite_integer(),
        unix_millis().ok_or(Error::Internal)?,
    ])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let review = parse(text(row, 0)?)?;
        let identity = identity_for_review(db, &review)?;
        let run = row.get::<_, Option<String>>(1)?;
        let monitor = match run {
            Some(run) => Some(MonitoredReview {
                identity: identity.clone(),
                review: review.clone(),
                run: parse(&run)?,
                generation: revision(row.get(2)?)?,
                settings,
            }),
            None => None,
        };
        items.push(TrackedReview {
            review,
            identity,
            settings,
            observed_before,
            monitor,
            discovery_head: row
                .get::<_, Option<String>>(3)?
                .map(|sha| parse(&sha))
                .transpose()?,
        });
    }
    Ok(items)
}

fn record_discovery(
    tx: &mut WriteTransaction<'_>,
    target: TrackedReview,
    observation: Option<DiscoveryEvidence>,
) -> Result<(), Error> {
    let db = &**tx;
    let head = target.discovery_head.ok_or(Error::Internal)?;
    let current = crate::sqlite::queue::source_for_review(db, &target.review)?;
    if target.settings != settings::revision(db)?
        || current.identity != target.identity
        || current.head_sha != head
        || !configured(db, &target.identity)?
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_discoveries WHERE review_id=?1)",
            [target.review.as_str()],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::StaleRevision);
    }
    let complete = observation
        .as_ref()
        .is_some_and(|value| value.approved_reviewers.is_some() && value.discussions.is_some());
    let delay = if complete {
        DISCOVERY_REFRESH_MS
    } else {
        DISCOVERY_RETRY_MS
    };
    if let Some(value) = observation {
        if value.review.identity != target.identity
            || value.review.updated_at_ms < current.updated_at_ms
        {
            return Err(Error::StaleRevision);
        }
        crate::sqlite::queue::check_observation(db, target.observed_before, &value.review)?;
        let reviewers = observations::monitored_reviewers(db, value.authenticated_actor)?;
        let approval = value
            .approved_reviewers
            .map(|actors| actors.into_iter().any(|actor| reviewers.contains(&actor)));
        let comments = value.discussions.map(|threads| {
            crate::sqlite::queue::stage::count_discussions(
                threads
                    .into_iter()
                    .map(|thread| (thread.resolution, thread.notes)),
                &reviewers,
            )
        });
        save_observations(tx, std::slice::from_ref(&value.review))?;
        crate::sqlite::queue::stage::observe_signals(
            tx,
            &target.review,
            target.settings,
            &value.review.head_sha,
            value.observed_at_ms,
            approval,
            comments,
        )?;
        if let Some(fingerprint) = value.discussion_fingerprint {
            crate::sqlite::queue::discussions::record(
                tx,
                &target.review,
                target.settings,
                value.observed_at_ms,
                fingerprint,
            )?;
        }
    }
    tx.execute(
        "INSERT INTO review_discovery_due VALUES(?1,?2,?3,?4)
         ON CONFLICT(review_id) DO UPDATE SET settings_revision=excluded.settings_revision,
            source_sha=excluded.source_sha,next_due_at_ms=excluded.next_due_at_ms",
        params![
            target.review.as_str(),
            target.settings.as_sqlite_integer(),
            head.as_str(),
            unix_millis().ok_or(Error::Internal)?.saturating_add(delay)
        ],
    )?;
    Ok(())
}

fn record(
    tx: &mut WriteTransaction<'_>,
    tracked: TrackedReview,
    observation: WorkflowSnapshot,
) -> Result<(), Error> {
    let db = &**tx;
    if tracked.settings != settings::revision(db)?
        || !configured(db, &tracked.identity)?
        || observation.review.identity != tracked.identity
        || identity_for_review(db, &tracked.review)? != tracked.identity
    {
        return Err(Error::StaleRevision);
    }
    crate::sqlite::queue::check_observation(db, tracked.observed_before, &observation.review)?;
    let local_updated: i64 = db.query_row(
        "SELECT updated_at_ms FROM reviews WHERE review_id=?1",
        [tracked.review.as_str()],
        |row| row.get(0),
    )?;
    if local_updated > observation.review.updated_at_ms {
        return Err(Error::StaleRevision);
    }
    let reviewers = observations::monitored_reviewers(db, observation.authenticated_actor)?;
    let owned = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retained_reviews WHERE review_id=?1)
                OR EXISTS(SELECT 1 FROM followup_monitors WHERE review_id=?1)",
        [tracked.review.as_str()],
        |row| row.get::<_, bool>(0),
    )?;
    let events = if owned {
        gitlab::collect(db, &tracked.review, &observation, &reviewers)?
    } else {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_discoveries WHERE review_id=?1)",
            [tracked.review.as_str()],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Error::StaleRevision);
        }
        Vec::new()
    };
    save_observations(tx, std::slice::from_ref(&observation.review))?;
    crate::sqlite::queue::stage::observe_source(
        tx,
        &tracked.review,
        tracked.settings,
        &observation,
        &reviewers,
    )?;
    publish(tx, &events)?;
    let Some(mut target) = tracked.monitor else {
        return Ok(());
    };
    let review = &target.review;
    let initial = target.generation.as_sqlite_integer() == 0;
    if !initial {
        match active(tx, &target) {
            Err(Error::StaleRevision) => return Ok(()),
            result => result?,
        }
    }
    let db = &**tx;
    let now = unix_millis().ok_or(Error::Internal)?;
    let keys = [
        ResourceKey::Followup(Some(review.clone())),
        ResourceKey::Review(Some(review.clone())),
        ResourceKey::Queue,
    ];
    let approval = observation.reviewer_approval(&reviewers);
    if initial {
        if observation.review.state != MergeRequestState::Open || approval != Some(false) {
            return Ok(());
        }
        let sql = format!(
            "SELECT {ASSIGNED_RUN} FROM reviews r WHERE r.review_id=?1
               AND (SELECT automatic FROM followup_preferences WHERE singleton=1)=1
               AND NOT EXISTS(SELECT 1 FROM followup_monitors m WHERE m.review_id=r.review_id)"
        );
        let assigned: Option<String> = db
            .query_row(&sql, [review.as_str()], |row| row.get(0))
            .optional()?
            .flatten();
        if assigned.as_deref() != Some(target.run.as_str()) {
            return Ok(());
        }
        target.generation = revision(1)?;
        db.execute(
            "INSERT INTO followup_monitors(review_id,run_id,generation,state,reviewer_id,binding_verified,updated_at_ms,last_complete_observation_ms)
             VALUES(?1,?2,1,'enabled',?3,1,?4,?5)",
            params![review.as_str(),target.run.as_str(),observation.authenticated_actor.to_string(),now,observation.observed_at_ms],
        )?;
        observations::add_reviewer_threads(
            db,
            review,
            target.generation,
            &observation,
            &reviewers,
            None,
            true,
        )?;
        advance_queue(tx)?;
        crate::events::record(tx, &keys)?;
        return Ok(());
    }
    let (reviewer, previous_complete_at): (Option<String>, Option<i64>) = db.query_row(
        "SELECT reviewer_id,last_complete_observation_ms FROM followup_monitors WHERE review_id=?1",
        [review.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if previous_complete_at.is_some_and(|previous| previous > observation.observed_at_ms) {
        return Err(Error::StaleRevision);
    }
    if reviewer.as_deref() != Some(observation.authenticated_actor.to_string().as_str()) {
        return hold(tx, review, now, "monitored_reviewer_changed");
    }
    let stopped = match (&observation.review.state, approval) {
        (MergeRequestState::Closed | MergeRequestState::Merged, _) => {
            Some(("archived", "merge_request_closed"))
        }
        (_, Some(true)) => Some(("paused", "reviewer_approval_confirmed")),
        _ => None,
    };
    if let Some((state, reason)) = stopped {
        db.execute(
            "UPDATE followup_monitors SET state=?2,reason=?3,updated_at_ms=max(updated_at_ms,?4)
             WHERE review_id=?1",
            params![review.as_str(), state, reason, now],
        )?;
        if state == "archived" {
            db.execute(
                "UPDATE followup_batches SET state='cancelled',hold_reason=?2
                 WHERE review_id=?1 AND authority_verified=1 AND state='pending'",
                params![review.as_str(), reason],
            )?;
        }
    } else if approval.is_none() {
        return hold(tx, review, now, "reviewer_approval_unknown");
    } else {
        if let Err(error) = observations::require_known_threads(
            db,
            review,
            target.generation,
            &observation,
            &reviewers,
        ) {
            if error == Error::Conflict {
                return hold(tx, review, now, "monitored_discussion_unavailable");
            }
            return Err(Error::Internal);
        }
        let changed = db.execute(
            "UPDATE followup_monitors SET reason=NULL,updated_at_ms=max(updated_at_ms,?2)
             WHERE review_id=?1 AND reason IS NOT NULL",
            params![review.as_str(), now],
        )?;
        let selected = observations::add_reviewer_threads(
            db,
            review,
            target.generation,
            &observation,
            &reviewers,
            previous_complete_at,
            true,
        )?;
        let evidence = observations::adopt_remote(db, &target, &observation, &reviewers, now)?;
        db.execute(
            "UPDATE followup_monitors SET last_complete_observation_ms=?2 WHERE review_id=?1",
            params![review.as_str(), observation.observed_at_ms],
        )?;
        if !evidence && changed == 0 && !selected {
            return Ok(());
        }
    }
    advance_queue(tx)?;
    crate::events::record(tx, &keys)?;
    Ok(())
}

fn active(db: &Connection, target: &MonitoredReview) -> Result<(), Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM followup_monitors m JOIN reviews r USING(review_id)
           WHERE m.review_id=?1 AND m.run_id=?2 AND m.generation=?3 AND {ACTIVE})"
    );
    let unchanged: bool = db.query_row(
        &sql,
        params![
            target.review.as_str(),
            target.run.as_str(),
            target.generation.as_sqlite_integer()
        ],
        |row| row.get(0),
    )?;
    if !unchanged || target.settings != settings::revision(db)? {
        return Err(Error::StaleRevision);
    }
    Ok(())
}

fn hold(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    now: i64,
    reason: &str,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE followup_monitors SET reason=?2,updated_at_ms=max(updated_at_ms,?3)
         WHERE review_id=?1 AND reason IS NOT ?2",
        params![review.as_str(), reason, now],
    )?;
    if changed != 0 {
        advance_queue(tx)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Followup(Some(review.clone())),
                ResourceKey::Review(Some(review.clone())),
                ResourceKey::Queue,
            ],
        )?;
    }
    Ok(())
}
