//! The poll of tracked reviews: each configured review the user follows, or that a monitor
//! watches, read again from its merge request; what changed recorded, an automatic monitor
//! started, archived, paused or held, and the discovery evidence of the reviews no one owns yet.

use std::sync::LazyLock;

use reviewq_protocol::api::followups::MonitorReason;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{GitSha, ReviewId, RunId};
use reviewq_store::WriteTransaction;
use reviewq_store::events::head;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::Followups;
use super::batches::monitor_allows;
use super::monitors::{
    active, archive_monitor, clear_monitor_reason, pause_on_approval, record_complete_observation,
    set_monitor_reason, start_monitor,
};
use super::observations::{
    add_reviewer_threads, adopt_remote, monitored_reviewers, require_known_threads,
};
use crate::Error;
use crate::notifications::{collect, publish};
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{DiscoveryEvidence, ReviewListing, WorkflowSnapshot};
use crate::queue;
use crate::rows::{parse, stored, text};
use crate::settings;

/// The run a review's first automatic monitor follows: the run of its newest published report,
/// else its only run, over the review `r`.
const ASSIGNED_RUN: &str = "coalesce(
    (SELECT x.run_id FROM runs x JOIN report_heads h USING(run_id)
      JOIN report_versions v USING(run_id,receipt_id)
      WHERE x.review_id=r.review_id
      ORDER BY v.published_at_ms DESC,v.receipt_id DESC LIMIT 1),
    (SELECT min(x.run_id) FROM runs x WHERE x.review_id=r.review_id HAVING count(*)=1))";
/// How long complete discovery evidence holds before the review is read again.
const DISCOVERY_REFRESH_MS: i64 = 5 * 60 * 1000;
/// How long incomplete discovery evidence holds before the review is read again.
const DISCOVERY_RETRY_MS: i64 = 60 * 1000;
/// A review someone owns: it has a monitor or is retained, over the monitor `m` and the review
/// `r`.
const OWNED: &str = "(m.review_id IS NOT NULL OR EXISTS(SELECT 1 FROM retained_reviews x WHERE x.review_id=r.review_id))";
/// How many tracked reviews one poll reads.
const POLL_PAGE: u16 = 8;
/// An active automatic monitor, over the monitor `m` and the review `r`.
pub(super) static ACTIVE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "m.binding_verified=1 AND {allows} AND m.run_id IS NOT NULL
       AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)",
        allows = monitor_allows(false),
    )
});

/// One monitored review and its exact current registration/configuration proof.
#[derive(Clone)]
pub struct MonitoredReview {
    pub review: ReviewId,
    pub run: RunId,
    pub identity: MrIdentity,
    pub generation: Revision,
    pub settings: Revision,
}

/// One tracked provider review and its current optional automatic monitor.
struct TrackedReview {
    review: ReviewId,
    identity: MrIdentity,
    settings: Revision,
    observed_before: EventCursor,
    monitor: Option<MonitoredReview>,
    discovery_head: Option<GitSha>,
}

impl Followups<'_> {
    /// Reads one page of tracked reviews after `after` from their merge requests and records
    /// what each shows. Answers the review to start the next page after, or `None` at the end.
    /// A lost race on one review skips it; any other error ends the poll.
    pub async fn poll_monitored(
        &self,
        source: &dyn ReviewListing,
        after: Option<ReviewId>,
    ) -> Result<Option<ReviewId>, Error> {
        let store = self.core.store();
        let git_hosting = settings::git_hosting(self.core)?.descriptor().short_name;
        let rows = store.read(move |db| list(db, after, POLL_PAGE)).await?;
        let next = (rows.len() == usize::from(POLL_PAGE))
            .then(|| rows.last().map(|row| row.review.clone()))
            .flatten();
        for row in rows {
            let committed = if row.discovery_head.is_some() {
                let observation = match source.discovery_evidence(row.identity.clone()).await {
                    Ok(observation) => Some(observation),
                    Err(Error::StaleRevision) => return Err(Error::StaleRevision),
                    Err(_) => None,
                };
                store
                    .write(move |tx| record_discovery(tx, row, observation))
                    .await
            } else {
                match source.workflow_snapshot(row.identity.clone()).await {
                    Ok(observation) => {
                        store
                            .write(move |tx| record(tx, row, observation, git_hosting))
                            .await
                    }
                    Err(_) => match row.monitor {
                        Some(monitor) => self.record_unavailable(monitor).await,
                        None => continue,
                    },
                }
            };
            if let Err(error) = committed
                && !matches!(error, Error::StaleRevision | Error::Conflict)
            {
                return Err(error);
            }
        }
        Ok(next)
    }

    /// Holds an active monitor whose merge request could not be read.
    async fn record_unavailable(&self, target: MonitoredReview) -> Result<(), Error> {
        if target.generation.as_sqlite_integer() == 0 {
            return Ok(());
        }
        self.core
            .store()
            .write(move |tx| {
                active(tx, &target)?;
                set_monitor_reason(
                    tx,
                    &target.review,
                    unix_millis().ok_or(Error::Internal)?,
                    MonitorReason::SourceUnavailable,
                )
            })
            .await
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
                  AND NOT EXISTS(SELECT 1 FROM followup_discovery_due s WHERE s.review_id=r.review_id
                    AND s.settings_revision=?3 AND s.source_sha=r.head_sha AND s.next_due_at_ms>?4)))
         ORDER BY r.review_id LIMIT ?2",
        ACTIVE = ACTIVE.as_str(),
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
        let identity = queue::identity(db, &review)?;
        let run = row.get::<_, Option<String>>(1)?;
        let monitor = match run {
            Some(run) => Some(MonitoredReview {
                identity: identity.clone(),
                review: review.clone(),
                run: parse(&run)?,
                generation: stored::<_, i64>(row.get(2)?)?,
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
    let current = queue::source(db, &target.review)?;
    if target.settings != settings::revision(db)?
        || current.identity != target.identity
        || current.head_sha != head
        || !queue::configured(db, &target.identity)?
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
        queue::check_observation(db, target.observed_before, &value.review)?;
        let reviewers = monitored_reviewers(db, &value.authenticated_actor)?;
        let approval = value
            .approved_reviewers
            .map(|actors| actors.into_iter().any(|actor| reviewers.contains(&actor)));
        let comments = value.discussions.map(|threads| {
            queue::count_discussions(
                threads.iter().map(|thread| {
                    let notes = thread.notes.iter();
                    (
                        thread.resolution,
                        notes.map(|note| (&note.author, note.created_at_ms)),
                    )
                }),
                &reviewers,
            )
        });
        queue::save_observations(tx, std::slice::from_ref(&value.review))?;
        queue::observe_signals(
            tx,
            &target.review,
            target.settings,
            &value.review.head_sha,
            value.observed_at_ms,
            approval,
            comments,
        )?;
        if let Some(fingerprint) = value.discussion_fingerprint {
            queue::record_discussions(
                tx,
                &target.review,
                target.settings,
                value.observed_at_ms,
                fingerprint,
            )?;
        }
    }
    tx.execute(
        "INSERT INTO followup_discovery_due VALUES(?1,?2,?3,?4)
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
    git_hosting: &'static str,
) -> Result<(), Error> {
    let db = &**tx;
    if tracked.settings != settings::revision(db)?
        || !queue::configured(db, &tracked.identity)?
        || observation.review.identity != tracked.identity
        || queue::identity(db, &tracked.review)? != tracked.identity
    {
        return Err(Error::StaleRevision);
    }
    queue::check_observation(db, tracked.observed_before, &observation.review)?;
    let local_updated: i64 = db.query_row(
        "SELECT updated_at_ms FROM reviews WHERE review_id=?1",
        [tracked.review.as_str()],
        |row| row.get(0),
    )?;
    if local_updated > observation.review.updated_at_ms {
        return Err(Error::StaleRevision);
    }
    let reviewers = monitored_reviewers(db, &observation.authenticated_actor)?;
    let owned = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retained_reviews WHERE review_id=?1)
                OR EXISTS(SELECT 1 FROM followup_monitors WHERE review_id=?1)",
        [tracked.review.as_str()],
        |row| row.get::<_, bool>(0),
    )?;
    let events = if owned {
        collect(db, &tracked.review, &observation, &reviewers, git_hosting)?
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
    queue::save_observations(tx, std::slice::from_ref(&observation.review))?;
    queue::observe_source(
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
        target.generation = stored::<_, i64>(1)?;
        start_monitor(db, review, &target.run, now, &observation)?;
        add_reviewer_threads(
            db,
            review,
            target.generation,
            &observation,
            &reviewers,
            None,
            true,
        )?;
        queue::advance(tx)?;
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
        return set_monitor_reason(tx, review, now, MonitorReason::ReviewerChanged);
    }
    if matches!(
        observation.review.state,
        MergeRequestState::Closed | MergeRequestState::Merged
    ) {
        archive_monitor(db, review, now)?;
    } else if approval == Some(true) {
        pause_on_approval(db, review, now)?;
    } else if approval.is_none() {
        return set_monitor_reason(tx, review, now, MonitorReason::ApprovalUnknown);
    } else {
        if let Err(error) =
            require_known_threads(db, review, target.generation, &observation, &reviewers)
        {
            if error == Error::Conflict {
                return set_monitor_reason(tx, review, now, MonitorReason::DiscussionUnavailable);
            }
            return Err(Error::Internal);
        }
        let cleared = clear_monitor_reason(db, review, now)?;
        let selected = add_reviewer_threads(
            db,
            review,
            target.generation,
            &observation,
            &reviewers,
            previous_complete_at,
            true,
        )?;
        let evidence = adopt_remote(db, &target, &observation, &reviewers, now)?;
        record_complete_observation(db, review, observation.observed_at_ms)?;
        if !evidence && !cleared && !selected {
            return Ok(());
        }
    }
    queue::advance(tx)?;
    crate::events::record(tx, &keys)?;
    Ok(())
}
