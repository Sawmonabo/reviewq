//! What the screen views of follow-ups: the preferences, a review's enrollment, its results page
//! and its assessments page, with the two page cursors.

use reviewq_protocol::api::followups::{
    self as dto, BatchState, MonitorState, NextAction, ResultKind,
};
use reviewq_protocol::api::reports::FindingConclusion;
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::{
    GitSha, PageCursor, ReceiptId, ResourceId, ReviewId, RunId, SubmissionId,
};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::page_fit::fit_page;
use crate::rows::{parsed, parsed_optional, stored, text};
use crate::sqlite::queue::identity_for_review;
use crate::sqlite::workspace::{allow_review, scope};
use crate::{Core, Error};

/// The most original notes one monitor generation selects.
pub const MAX_SELECTED_NOTES: u16 = 500;
/// The largest results page, and the size of a page asked for without a limit.
const MAX_RESULTS: u16 = 20;
/// The largest assessments page.
const MAX_ASSESSMENTS: u16 = 500;
/// The size of an assessments page asked for without a limit.
const DEFAULT_ASSESSMENTS: u16 = 50;
/// The most bytes one assessments reply holds; a longer page is cut in half until it fits.
const MAX_PAGE_BYTES: usize = 512 * 1024;
/// The finding IDs a result summary names before it says there are more.
const PREVIEW_FINDINGS: usize = 12;

/// The automatic follow-up setting and its revision.
pub struct Preferences {
    pub automatic: bool,
    pub concurrency: u8,
    pub revision: Revision,
}

struct Monitor {
    run: Option<RunId>,
    generation: Revision,
    state: MonitorState,
    policy_override: Option<bool>,
    binding_verified: bool,
    reason: Option<String>,
    updated_at_ms: i64,
    selections: Vec<SelectedThread>,
}

struct SelectedThread {
    original_note_id: String,
    discussion_id: Option<String>,
    reviewer_id: Option<String>,
    selected: bool,
    version: Option<String>,
    resolved: Option<bool>,
    finding_ids: Vec<String>,
}

struct Batch {
    id: String,
    run: Option<RunId>,
    generation: Revision,
    state: BatchState,
    member_count: u64,
    verified: bool,
    source_sha: Option<GitSha>,
    target_sha: Option<GitSha>,
    submission: Option<SubmissionId>,
    hold_reason: Option<String>,
    due_at_ms: Option<i64>,
    first_at_ms: i64,
    latest_at_ms: i64,
    completed_at_ms: Option<i64>,
}

struct ResultSummary {
    batch_id: String,
    run: RunId,
    report: Option<ReceiptId>,
    kind: ResultKind,
    checked_sha: Option<GitSha>,
    completed_at_ms: i64,
    concern_count: u64,
    finding_ids: Vec<String>,
    more_finding_ids: bool,
    reason_preview: Option<String>,
}

struct Enrollment {
    preferences: Preferences,
    monitor: Option<Monitor>,
    batches: Vec<Batch>,
    latest: Option<ResultSummary>,
    unviewed_batches: u64,
}

#[derive(Clone)]
struct ResultPosition {
    completed_at_ms: i64,
    batch_id: String,
}

struct ResultPage {
    items: Vec<ResultSummary>,
    has_more: bool,
}

struct Assessment {
    batch_id: String,
    receipt_id: Option<ReceiptId>,
    discussion_id: String,
    conclusion: FindingConclusion,
    reason: String,
    next_action: NextAction,
    finding_ids: Vec<String>,
    ordinal: i64,
}

#[derive(Clone)]
struct AssessmentPosition {
    through_batch_id: String,
    ordinal: i64,
    discussion_id: String,
}

enum AssessmentSelection {
    Unviewed { through: Option<String> },
    Batch(String),
}

struct AssessmentPage {
    items: Vec<Assessment>,
    through_batch_id: Option<String>,
    has_more: bool,
}

/// The results page's sealed position: the completion time and batch of its last item.
#[derive(Deserialize, Serialize)]
struct ResultCursor(i64, String);

/// The assessments page's sealed position: the batch it is pinned through, then the result
/// ordinal and discussion of its last item.
#[derive(Deserialize, Serialize)]
struct AssessmentCursor(String, i64, String);

/// The preferences, for an actor with a workspace.
pub(super) async fn read_preferences(
    core: &Core,
    actor: Actor,
) -> Result<Snapshot<dto::FollowupPreferences>, Error> {
    let stored = core
        .store()
        .read(move |db| {
            scope(db, &actor)?;
            snapshot(db, preferences(db)?)
        })
        .await?;
    Ok(Snapshot {
        value: project_preferences(stored.value)?,
        cursor: stored.cursor,
    })
}

/// The review's monitor, its latest batches, its latest result and the count of results the
/// actor has not viewed.
pub(super) async fn read_enrollment(
    core: &Core,
    actor: Actor,
    review: ReviewId,
) -> Result<Snapshot<dto::Enrollment>, Error> {
    let stored = core
        .store()
        .read(move |db| {
            authorize(db, &actor, &review)?;
            let mut latest = results(db, &review, None, 1)?.items;
            let unviewed = db.query_row(
                "SELECT count(*) FROM followup_results r
                 WHERE r.review_id=?1 AND NOT EXISTS (SELECT 1 FROM followup_result_reads v
                       WHERE v.viewer_key=?2 AND v.review_id=r.review_id AND v.batch_id=r.batch_id)",
                params![review.as_str(), actor.key().as_slice()],
                |row| row.get::<_, i64>(0),
            )?;
            let value = Enrollment {
                preferences: preferences(db)?,
                monitor: monitor(db, &review)?,
                batches: batches(db, &review)?,
                latest: latest.pop(),
                unviewed_batches: stored(unviewed)?,
            };
            snapshot(db, value)
        })
        .await?;
    Ok(Snapshot {
        value: project_enrollment(stored.value)?,
        cursor: stored.cursor,
    })
}

/// One page of the review's results, newest first. `review` is the path's text: the cursor is
/// opened before the review is parsed.
pub(super) async fn read_results(
    core: &Core,
    actor: Actor,
    review: &str,
    limit: Option<u16>,
    cursor: Option<String>,
) -> Result<Snapshot<Page<dto::ResultSummary>>, Error> {
    let limit = limit.unwrap_or(MAX_RESULTS);
    let scope = format!("browser-followup-results:{limit}:{review}");
    let after = cursor
        .as_deref()
        .map(|token| {
            let ResultCursor(time, batch_id) = core.decode_cursor(scope.as_bytes(), token)?;
            Ok::<_, Error>(ResultPosition {
                completed_at_ms: time,
                batch_id,
            })
        })
        .transpose()?;
    let review: ReviewId = review.parse().map_err(|_| Error::InvalidRequest)?;
    if !(1..=MAX_RESULTS).contains(&limit) {
        return Err(Error::InvalidRequest);
    }
    let stored = core
        .store()
        .read(move |db| {
            authorize(db, &actor, &review)?;
            snapshot(db, results(db, &review, after, limit)?)
        })
        .await?;
    let next = stored
        .value
        .has_more
        .then(|| {
            let item = stored.value.items.last().ok_or(Error::Internal)?;
            let token = core.encode_cursor(
                scope.as_bytes(),
                &ResultCursor(item.completed_at_ms, item.batch_id.clone()),
            )?;
            page_cursor(token)
        })
        .transpose()?;
    let items = stored
        .value
        .items
        .into_iter()
        .map(project_result)
        .collect::<Result<_, _>>()?;
    Ok(Snapshot {
        value: Page::new(items, next).ok_or(Error::Internal)?,
        cursor: stored.cursor,
    })
}

/// One page of assessments as the reply's JSON bytes: those of results the actor has not
/// viewed, pinned through one batch, or those of one batch. The page is halved until it fits
/// `MAX_PAGE_BYTES`. `review` is the path's text: the cursor is opened before it is parsed.
pub(super) async fn read_assessments(
    core: &Core,
    actor: Actor,
    review: &str,
    limit: Option<u16>,
    cursor: Option<String>,
    through_batch_id: Option<ResourceId>,
    batch_id: Option<ResourceId>,
) -> Result<Vec<u8>, Error> {
    let limit = limit.unwrap_or(DEFAULT_ASSESSMENTS);
    if !(1..=MAX_ASSESSMENTS).contains(&limit) {
        return Err(Error::InvalidRequest);
    }
    let (selection, scope) = match (batch_id, through_batch_id) {
        (Some(_), Some(_)) => return Err(Error::InvalidRequest),
        (Some(batch), None) => (
            AssessmentSelection::Batch(batch.as_str().to_owned()),
            format!(
                "browser-followup-assessments-batch:{limit}:{review}:{batch}",
                batch = batch.as_str()
            ),
        ),
        (None, through) => (
            AssessmentSelection::Unviewed {
                through: through.map(|id| id.as_str().to_owned()),
            },
            format!("browser-followup-assessments:{limit}:{review}"),
        ),
    };
    let after = cursor
        .as_deref()
        .map(|token| {
            let AssessmentCursor(through_batch_id, ordinal, discussion_id) =
                core.decode_cursor(scope.as_bytes(), token)?;
            Ok::<_, Error>(AssessmentPosition {
                through_batch_id,
                ordinal,
                discussion_id,
            })
        })
        .transpose()?;
    let review: ReviewId = review.parse().map_err(|_| Error::InvalidRequest)?;
    let stored = core
        .store()
        .read(move |db| {
            authorize(db, &actor, &review)?;
            snapshot(
                db,
                assessments(db, &actor, &review, selection, after, limit)?,
            )
        })
        .await?;
    let through = stored.value.through_batch_id.map(resource).transpose()?;
    let items = stored
        .value
        .items
        .into_iter()
        .map(|item| {
            let ordinal = item.ordinal;
            Ok::<_, Error>((project_assessment(item)?, ordinal))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let build = |count: usize| {
        let prefix = &items[..count];
        let next_cursor = if stored.value.has_more || count < items.len() {
            let (last, ordinal) = prefix.last().ok_or(Error::PayloadTooLarge)?;
            let id = through.as_ref().ok_or(Error::Internal)?;
            let token = core.encode_cursor(
                scope.as_bytes(),
                &AssessmentCursor(
                    id.as_str().to_owned(),
                    *ordinal,
                    last.discussion_id.as_str().to_owned(),
                ),
            )?;
            Some(page_cursor(token)?)
        } else {
            None
        };
        let value: dto::AssessmentsResponse<&dto::FollowupAssessment> = Success {
            data: dto::AssessmentPage {
                items: prefix.iter().map(|(item, _)| item).collect(),
                next_cursor,
                through_batch_id: through.clone(),
            },
            cursor: stored.cursor,
        };
        serde_json::to_vec(&value).map_err(|_| Error::Internal)
    };
    fit_page(
        items.len(),
        build,
        |bytes| Ok(bytes.len() <= MAX_PAGE_BYTES),
    )
}

/// The preferences as the API carries them.
pub fn project_preferences(value: Preferences) -> Result<dto::FollowupPreferences, Error> {
    Ok(dto::FollowupPreferences {
        automatic: value.automatic,
        auto_review_concurrency: value.concurrency,
        revision: value.revision,
    })
}

/// Refuses an actor who may not see the review.
pub(crate) fn authorize(db: &Connection, actor: &Actor, review: &ReviewId) -> Result<(), Error> {
    let access = scope(db, actor)?;
    let identity = identity_for_review(db, review)?;
    allow_review(db, access, review, &identity)
}

/// The stored preferences, or today's defaults before the first save.
pub(crate) fn preferences(db: &Connection) -> Result<Preferences, Error> {
    let (automatic, concurrency, value) = db
        .query_row(
            "SELECT automatic, active_limit, revision FROM followup_preferences WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((false, 2, 0));
    Ok(Preferences {
        automatic,
        concurrency,
        revision: stored::<_, i64>(value)?,
    })
}

fn project_enrollment(value: Enrollment) -> Result<dto::Enrollment, Error> {
    Ok(dto::Enrollment {
        preferences: project_preferences(value.preferences)?,
        monitor: value.monitor.map(project_monitor).transpose()?,
        batches: value
            .batches
            .into_iter()
            .map(project_batch)
            .collect::<Result<_, _>>()?,
        latest_completed_result: value.latest.map(project_result).transpose()?,
        unviewed_batch_count: count(value.unviewed_batches)?,
    })
}

fn monitor(db: &Connection, review: &ReviewId) -> Result<Option<Monitor>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT run_id, generation, state, policy_override, binding_verified, reason, updated_at_ms
         FROM followup_monitors WHERE review_id=?1",
    )?;
    let mut rows = statement.query([review.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let generation = stored(row.get::<_, i64>(1)?)?;
    Ok(Some(Monitor {
        run: parsed_optional(row, 0)?,
        generation,
        state: parsed(row, 2)?,
        policy_override: row.get(3)?,
        binding_verified: row.get(4)?,
        reason: row.get(5)?,
        updated_at_ms: row.get(6)?,
        selections: selections(db, review, generation)?,
    }))
}

fn selections(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
) -> Result<Vec<SelectedThread>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT t.original_note_id, t.discussion_id, t.reviewer_id, t.selected, t.discussion_version,
           t.resolved, (SELECT json_group_array(f.finding_id) FROM (
                SELECT finding_id FROM followup_thread_findings
                WHERE review_id=t.review_id AND generation=t.generation AND original_note_id=t.original_note_id
                ORDER BY length(finding_id), finding_id LIMIT 50
           ) f)
         FROM followup_threads t WHERE t.review_id=?1 AND t.generation=?2
         ORDER BY t.original_note_id LIMIT ?3"
    )?;
    let mut rows = statement.query(params![
        review.as_str(),
        generation.as_sqlite_integer(),
        MAX_SELECTED_NOTES + 1
    ])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        if output.len() == usize::from(MAX_SELECTED_NOTES) {
            return Err(Error::PayloadTooLarge);
        }
        output.push(SelectedThread {
            original_note_id: row.get(0)?,
            discussion_id: row.get(1)?,
            reviewer_id: row.get(2)?,
            selected: row.get(3)?,
            version: row.get(4)?,
            resolved: row.get(5)?,
            finding_ids: finding_ids(row, 6)?,
        });
    }
    Ok(output)
}

fn batches(db: &Connection, review: &ReviewId) -> Result<Vec<Batch>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT b.batch_id, b.run_id, b.generation, b.state, b.authority_verified, b.source_sha,
            b.target_sha, b.submission_id, b.hold_reason, b.due_at_ms,
            b.first_observed_at_ms, b.latest_observed_at_ms, b.completed_at_ms,
            (SELECT count(*) FROM followup_members m WHERE m.review_id=b.review_id AND m.batch_id=b.batch_id)
         FROM followup_batches b WHERE b.review_id=?1
         ORDER BY b.latest_observed_at_ms DESC, b.batch_id DESC LIMIT 10"
    )?;
    let mut rows = statement.query([review.as_str()])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        output.push(Batch {
            id: row.get(0)?,
            run: parsed_optional(row, 1)?,
            generation: stored(row.get::<_, i64>(2)?)?,
            state: parsed(row, 3)?,
            verified: row.get(4)?,
            source_sha: parsed_optional(row, 5)?,
            target_sha: parsed_optional(row, 6)?,
            submission: parsed_optional(row, 7)?,
            hold_reason: row.get(8)?,
            due_at_ms: row.get(9)?,
            first_at_ms: row.get(10)?,
            latest_at_ms: row.get(11)?,
            completed_at_ms: row.get(12)?,
            member_count: stored(row.get::<_, i64>(13)?)?,
        });
    }
    Ok(output)
}

fn results(
    db: &Connection,
    review: &ReviewId,
    after: Option<ResultPosition>,
    limit: u16,
) -> Result<ResultPage, Error> {
    let (time, id) = after.as_ref().map_or((None, ""), |p| {
        (Some(p.completed_at_ms), p.batch_id.as_str())
    });
    let mut statement = db.prepare_cached(
        "SELECT r.batch_id, r.run_id, r.receipt_id, r.kind, r.checked_sha, r.completed_at_ms,
             (SELECT COUNT(*) FROM followup_assessments a
              WHERE a.review_id=r.review_id AND a.batch_id=r.batch_id),
             (SELECT json_group_array(f.finding_id) FROM (
                 SELECT DISTINCT finding_id FROM followup_assessment_findings
                 WHERE review_id=r.review_id AND batch_id=r.batch_id
                 ORDER BY length(finding_id), finding_id LIMIT ?5
             ) f),
             (SELECT substr(a.reason, 1, 150) FROM followup_assessments a
              WHERE a.review_id=r.review_id AND a.batch_id=r.batch_id
              ORDER BY a.discussion_id LIMIT 1)
         FROM followup_results r
         WHERE r.review_id=?1 AND (?2 IS NULL OR (r.completed_at_ms, r.batch_id)<(?2, ?3))
         ORDER BY r.completed_at_ms DESC, r.batch_id DESC LIMIT ?4",
    )?;
    let mut rows = statement.query(params![
        review.as_str(),
        time,
        id,
        limit + 1,
        PREVIEW_FINDINGS as i64 + 1,
    ])?;
    let mut items = Vec::with_capacity(usize::from(limit));
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            return Ok(ResultPage {
                items,
                has_more: true,
            });
        }
        let mut ids = finding_ids(row, 7)?;
        let more_finding_ids = ids.len() > PREVIEW_FINDINGS;
        ids.truncate(PREVIEW_FINDINGS);
        items.push(ResultSummary {
            batch_id: row.get(0)?,
            run: parsed(row, 1)?,
            report: parsed_optional(row, 2)?,
            kind: parsed(row, 3)?,
            checked_sha: parsed_optional(row, 4)?,
            completed_at_ms: row.get(5)?,
            concern_count: stored(row.get::<_, i64>(6)?)?,
            finding_ids: ids,
            more_finding_ids,
            reason_preview: row.get(8)?,
        });
    }
    Ok(ResultPage {
        items,
        has_more: false,
    })
}

fn assessments(
    db: &Connection,
    actor: &Actor,
    review: &ReviewId,
    selection: AssessmentSelection,
    after: Option<AssessmentPosition>,
    limit: u16,
) -> Result<AssessmentPage, Error> {
    let (through, exact) = match selection {
        AssessmentSelection::Unviewed { through } => (through, false),
        AssessmentSelection::Batch(id) => (Some(id), true),
    };
    let pinned = match (through, &after) {
        (Some(through), Some(after)) if through != after.through_batch_id => {
            return Err(Error::CursorExpired);
        }
        (Some(through), _) => Some(through),
        (None, Some(after)) => Some(after.through_batch_id.clone()),
        (None, None) => None,
    };
    let bound: Option<(i64, String)> = if let Some(requested) = pinned {
        Some(
            db.query_row(
                "SELECT ordinal, batch_id FROM followup_results WHERE review_id=?1 AND batch_id=?2",
                params![review.as_str(), requested],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?,
        )
    } else {
        db.query_row(
            "SELECT ordinal, batch_id FROM followup_results WHERE review_id=?1 ORDER BY ordinal DESC LIMIT 1",
            [review.as_str()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?
    };
    let Some((through, through_id)) = bound else {
        return Ok(AssessmentPage {
            items: Vec::new(),
            through_batch_id: None,
            has_more: false,
        });
    };
    let mut statement = db.prepare_cached(
        "SELECT a.batch_id, r.receipt_id, a.discussion_id, a.conclusion, a.reason, a.next_action,
            r.ordinal, (SELECT json_group_array(f.finding_id) FROM (
                 SELECT finding_id FROM followup_assessment_findings
                 WHERE review_id=a.review_id AND batch_id=a.batch_id AND discussion_id=a.discussion_id
                 ORDER BY length(finding_id), finding_id LIMIT 50
             ) f)
         FROM followup_results r JOIN followup_assessments a USING(review_id, batch_id)
         WHERE r.review_id=?1 AND r.ordinal BETWEEN CASE WHEN ?7 THEN ?2 ELSE 0 END AND ?2 AND
            (r.ordinal>?3 OR (r.ordinal=?3 AND a.discussion_id>?4))
            AND (?7 OR NOT EXISTS (SELECT 1 FROM followup_result_reads v
                WHERE v.viewer_key=?5 AND v.review_id=r.review_id AND v.batch_id=r.batch_id))
         ORDER BY r.ordinal, a.discussion_id LIMIT ?6"
    )?;
    let (ordinal, id) = after.as_ref().map_or((0, ""), |position| {
        (position.ordinal, position.discussion_id.as_str())
    });
    let mut rows = statement.query(params![
        review.as_str(),
        through,
        ordinal,
        id,
        actor.key().as_slice(),
        limit + 1,
        exact,
    ])?;
    let mut items = Vec::with_capacity(usize::from(limit));
    let mut has_more = false;
    while let Some(row) = rows.next()? {
        if items.len() == usize::from(limit) {
            has_more = true;
            break;
        }
        items.push(Assessment {
            batch_id: row.get(0)?,
            receipt_id: parsed_optional(row, 1)?,
            discussion_id: row.get(2)?,
            conclusion: parsed(row, 3)?,
            reason: row.get(4)?,
            next_action: parsed(row, 5)?,
            ordinal: row.get(6)?,
            finding_ids: finding_ids(row, 7)?,
        });
    }
    Ok(AssessmentPage {
        items,
        through_batch_id: Some(through_id),
        has_more,
    })
}

fn finding_ids(row: &Row<'_>, column: usize) -> Result<Vec<String>, Error> {
    serde_json::from_str(text(row, column)?).map_err(|_| Error::Internal)
}

fn project_monitor(value: Monitor) -> Result<dto::Monitor, Error> {
    let selections = value
        .selections
        .into_iter()
        .map(|item| {
            Ok::<_, Error>(dto::SelectedThread {
                original_note_id: resource(item.original_note_id)?,
                discussion_id: item.discussion_id.map(resource).transpose()?,
                reviewer_id: item.reviewer_id.map(resource).transpose()?,
                selected: item.selected,
                version: item.version.map(resource).transpose()?,
                resolved: item.resolved,
                finding_ids: item
                    .finding_ids
                    .into_iter()
                    .map(resource)
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(dto::Monitor {
        run_id: value.run,
        generation: value.generation,
        state: value.state,
        policy_override: value.policy_override,
        binding_verified: value.binding_verified,
        reason: value.reason,
        updated_at: time(value.updated_at_ms)?,
        selections,
    })
}

fn project_batch(value: Batch) -> Result<dto::Batch, Error> {
    Ok(dto::Batch {
        batch_id: resource(value.id)?,
        run_id: value.run,
        generation: value.generation,
        state: value.state,
        member_count: count(value.member_count)?,
        authority_verified: value.verified,
        checked_sha: value.source_sha,
        target_sha: value.target_sha,
        submission_id: value.submission,
        hold_reason: value.hold_reason,
        due_at: value.due_at_ms.map(time).transpose()?,
        first_observed_at: time(value.first_at_ms)?,
        latest_observed_at: time(value.latest_at_ms)?,
        completed_at: value.completed_at_ms.map(time).transpose()?,
    })
}

fn project_result(value: ResultSummary) -> Result<dto::ResultSummary, Error> {
    Ok(dto::ResultSummary {
        batch_id: resource(value.batch_id)?,
        run_id: value.run,
        receipt_id: value
            .report
            .map(|receipt| resource(receipt.as_str()))
            .transpose()?,
        kind: value.kind,
        checked_sha: value.checked_sha,
        completed_at: time(value.completed_at_ms)?,
        concern_count: count(value.concern_count)?,
        finding_ids: value
            .finding_ids
            .into_iter()
            .map(resource)
            .collect::<Result<_, _>>()?,
        more_finding_ids: value.more_finding_ids,
        reason_preview: value.reason_preview,
    })
}

fn project_assessment(value: Assessment) -> Result<dto::FollowupAssessment, Error> {
    Ok(dto::FollowupAssessment {
        batch_id: resource(value.batch_id)?,
        receipt_id: value
            .receipt_id
            .map(|id| resource(id.as_str()))
            .transpose()?,
        discussion_id: resource(value.discussion_id)?,
        conclusion: value.conclusion,
        reason: value.reason,
        next_action: value.next_action,
        finding_ids: value
            .finding_ids
            .into_iter()
            .map(resource)
            .collect::<Result<_, _>>()?,
    })
}

fn resource(value: impl AsRef<str>) -> Result<ResourceId, Error> {
    ResourceId::new(value.as_ref()).map_err(|_| Error::Internal)
}

fn page_cursor(value: String) -> Result<PageCursor, Error> {
    PageCursor::new(&value).map_err(|_| Error::Internal)
}

fn time(value: i64) -> Result<Timestamp, Error> {
    Timestamp::from_unix_milliseconds(value).ok_or(Error::Internal)
}

fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}
