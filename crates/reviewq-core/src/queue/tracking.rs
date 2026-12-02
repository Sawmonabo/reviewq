//! Tracking a merge request by hand, and the tickets a retained review keeps.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::tracking as dto;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{ReviewId, TicketKey};
use reviewq_protocol::reply::Success;
use rusqlite::{Connection, params};

use super::Queue;
use super::reviews::{check_observation, configured, save_observations, source};
use crate::Core;
use crate::Error;
use crate::access::JIRA;
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::events::{Snapshot, snapshot};
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::providers::issue_trackers::provider::TicketIdentity;
use crate::settings::{self, RuntimeSources};
use crate::workspace::WorkspaceStore;

pub struct TrackReview {
    pub settings: Revision,
    pub before: EventCursor,
    pub review: ReviewSource,
    pub tickets: Vec<TicketIdentity>,
}

pub struct TrackedReviewReceipt {
    pub id: ReviewId,
    pub review: ReviewSource,
}

#[derive(Eq, PartialEq)]
pub struct TicketAuthority {
    pub settings: Revision,
    pub estimate_fields: Vec<String>,
}

pub trait TrackingStore: Send + Sync {
    fn track(
        &self,
        actor: Actor,
        input: TrackReview,
    ) -> BoxFuture<'_, Result<Snapshot<TrackedReviewReceipt>, Error>>;
    fn ticket_authority(
        &self,
        actor: Actor,
        key: TicketKey,
    ) -> BoxFuture<'_, Result<Snapshot<TicketAuthority>, Error>>;
}

impl TrackingStore for Core {
    fn track(
        &self,
        actor: Actor,
        input: TrackReview,
    ) -> BoxFuture<'_, Result<Snapshot<TrackedReviewReceipt>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().write(move |tx| {
                let db = &**tx;
                if settings::revision(db)? != input.settings {
                    return Err(Error::StaleRevision);
                }
                if !configured(db, &input.review.identity)? {
                    return Err(Error::NotFound);
                }
                check_observation(db, input.before, &input.review)?;
                let id = save_observations(tx, std::slice::from_ref(&input.review))?
                    .into_iter().next().ok_or(Error::Internal)?;
                let review = source(tx, &id)?;
                if review.head_sha != input.review.head_sha {
                    return Err(Error::Conflict);
                }
                let mut changed = tx.execute(
                    "INSERT INTO review_tracking VALUES (?1) ON CONFLICT DO NOTHING",
                    [id.as_str()],
                )? != 0;
                for ticket in input.tickets {
                    let affected = tx.prepare_cached(
                        "INSERT INTO retained_review_tickets VALUES (?1,?2,?3,
                           (SELECT event_head+1 FROM store_meta WHERE singleton=1))
                         ON CONFLICT(review_id,ticket_key) DO UPDATE SET title=excluded.title,verified_cursor=excluded.verified_cursor
                         WHERE title<>excluded.title AND verified_cursor<=?4",
                    )?.execute(params![id.as_str(),ticket.key.as_str(),ticket.title,input.before.as_sqlite_integer()])? != 0;
                    if !affected {
                        let same=tx.prepare_cached(
                            "SELECT title=?3 FROM retained_review_tickets WHERE review_id=?1 AND ticket_key=?2"
                        )?.query_row(params![id.as_str(),ticket.key.as_str(),ticket.title],|row|row.get::<_,bool>(0))?;
                        if !same {
                            return Err(Error::StaleRevision);
                        }
                    }
                    changed |= affected;
                }
                if changed {
                    super::advance(tx)?;
                    crate::events::record(tx, &[ResourceKey::Queue, ResourceKey::Review(Some(id.clone())), ResourceKey::Ticket(None)])?;
                }
                snapshot(tx, TrackedReviewReceipt {id, review})
            }).await
        })
    }

    fn ticket_authority(
        &self,
        actor: Actor,
        key: TicketKey,
    ) -> BoxFuture<'_, Result<Snapshot<TicketAuthority>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().read(move |db| {
                let present = db.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM scoped_issues WHERE ticket_key=?1)
                     OR EXISTS(SELECT 1 FROM retained_review_tickets WHERE ticket_key=?1)",
                )?.query_row([key.as_str()], |row| row.get::<_, bool>(0))?;
                if !present {
                    return Err(Error::NotFound);
                }
                let project = key.as_str().rsplit_once('-').map_or("", |(project, _)| project);
                let mut stmt = db.prepare_cached(
                    "SELECT b.estimate_field FROM scoped_issues i JOIN settings_boards b USING(board_id)
                     WHERE i.ticket_key=?1 AND b.estimate_field IS NOT NULL
                     UNION
                     SELECT b.estimate_field FROM settings_boards b
                     WHERE b.enabled=1 AND b.estimate_field IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM scoped_issues WHERE ticket_key=?1)
                       AND (json_array_length(b.issue_tracker_projects)=0 OR ?2 IN (SELECT value FROM json_each(b.issue_tracker_projects)))
                       AND EXISTS (
                           SELECT 1 FROM retained_review_tickets t JOIN reviews r USING(review_id)
                           JOIN settings_projects p USING(origin,project_id)
                           JOIN settings_repositories repo USING(project_id)
                           WHERE t.ticket_key=?1 AND (repo.board_selection='any'
                               OR r.project_id IN (SELECT value FROM json_each(b.projects)))
                       )
                     ORDER BY 1",
                )?;
                let estimate_fields = stmt.query_map(params![key.as_str(), project], |row| row.get(0))?
                    .collect::<Result<Vec<String>,_>>()?;
                snapshot(db, TicketAuthority { settings:settings::revision(db)?, estimate_fields })
            }).await
        })
    }
}

impl Queue<'_> {
    /// Tracks the merge request at the request's address, with the tickets it names that the
    /// issue tracker knows.
    pub async fn track(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        request: dto::TrackReviewRequest,
    ) -> Result<dto::TrackReviewResponse, Error> {
        let expected = request.expected_revision;
        let active = sources.current().await?;
        let scope = self.core.workspace_context(actor.clone()).await?;
        if expected != active.revision || expected != scope.value.revision {
            return Err(Error::StaleRevision);
        }
        let source = active.reader.ok_or(Error::Unavailable)?.reviews;
        let prospective = source
            .trackable_review(scope.value.projects, request.url)
            .await?;
        let mut tickets = Vec::new();
        if !prospective.candidate_tickets.is_empty() {
            let tracker = active.tickets.ok_or_else(|| {
                Error::Provider(JIRA.problem(ProblemKind::TicketUnverified, None))
            })?;
            for key in prospective.candidate_tickets {
                // Text such as `UTF-8` or `SHA-256` reads like a key. A candidate the issue
                // tracker answers no issue for, because none has that key or the saved account
                // may not see it, is not linked; one it could not check still stops the track.
                if let Some(ticket) = tracker.issue_identity(key).await? {
                    tickets.push(ticket);
                }
            }
        }
        let committed = TrackingStore::track(
            self.core,
            actor,
            TrackReview {
                settings: expected,
                before: scope.cursor,
                review: prospective.review,
                tickets,
            },
        )
        .await?;
        let id = committed.value.review.identity;
        Ok(Success {
            data: dto::TrackedReview {
                review_id: committed.value.id.clone(),
                project_id: id.project_id(),
                iid: id.iid(),
                source_sha: committed.value.review.head_sha.clone(),
            },
            cursor: committed.cursor,
        })
    }
}

pub(crate) fn retain_current_tickets(
    db: &Connection,
    observed: Option<EventCursor>,
) -> Result<bool, Error> {
    let changed = db.execute(
        "INSERT INTO retained_review_tickets(review_id,ticket_key,title,verified_cursor)
         SELECT si.review_id,si.ticket_key,min(i.title),coalesce(?1,0) FROM scoped_review_issues si
         JOIN scoped_issues i USING(board_id,ticket_key)
         WHERE EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=si.review_id)
         GROUP BY si.review_id,si.ticket_key
         ON CONFLICT(review_id,ticket_key) DO UPDATE SET title=excluded.title,verified_cursor=excluded.verified_cursor
         WHERE ?1 IS NOT NULL AND title<>excluded.title AND verified_cursor<excluded.verified_cursor",
        [observed.map(EventCursor::as_sqlite_integer)],
    )?;
    Ok(changed != 0)
}
