//! One review with its runs, and one run with its sessions.

use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, ReviewId, RunId, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};

use super::item::{ITEM_COLUMNS, ITEM_FROM, QueueItem, queue_item};
use super::reviews::{allow_review, scope};
use super::{PageContext, focus, page_context};
use crate::Error;
use crate::actor::Actor;
use crate::decisions::{self, Frontier};
use crate::providers::agents::identity::{AgentBinding, AgentIdentity, SessionTarget};
use crate::rows::{parse, parsed, path, text};
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::settings;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunPosition {
    pub context: PageContext,
    pub review_id: ReviewId,
    pub started_at_ms: i64,
    pub run_id: RunId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunSummary {
    pub run_id: RunId,
    pub started_at_ms: i64,
    pub lead_session_key: SessionKey,
    pub provider: HostProvider,
    pub lead_name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewOverview {
    pub item: QueueItem,
    pub our_discussions: Option<DiscussionCounts>,
    pub settings_revision: Revision,
    pub frontier: Frontier,
    pub runs: Vec<RunSummary>,
    pub next_run: Option<RunPosition>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscussionCounts {
    pub total: u32,
    pub open: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSummary {
    pub session_key: SessionKey,
    pub parent: Option<SessionKey>,
    pub provider: HostProvider,
    pub native_id: AgentSessionId,
    pub cwd: reviewq_utils::fs::AbsolutePath,
    pub metadata: crate::sessions::SessionMetadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionPosition {
    pub context: PageContext,
    pub run_id: RunId,
    pub session_key: SessionKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunDetail {
    pub lead: LeadTarget,
    pub lead_metadata: crate::sessions::SessionMetadata,
    pub sessions: Vec<SessionSummary>,
    pub next_session: Option<SessionPosition>,
    pub launch: Option<crate::launch::LaunchDetails>,
    pub request_evidence: Option<crate::launch::RequestEvidence>,
}

/// The registered lead of `run_id`, or `None` for a run with none.
pub fn lead_for_run(connection: &Connection, run_id: &RunId) -> Result<Option<LeadTarget>, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT r.review_id, r.lead_session_key, s.provider, s.profile, s.native_id, s.cwd
         FROM runs r JOIN sessions s ON s.run_id=r.run_id AND s.session_key=r.lead_session_key
         WHERE r.run_id=?1 AND s.parent_session_key IS NULL",
    )?;
    let mut rows = statement.query([run_id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let target = SessionTarget::new(parse(text(row, 0)?)?, run_id.clone(), parse(text(row, 1)?)?);
    let identity = AgentIdentity::new(parsed(row, 2)?, path(row.get(3)?)?, parse(text(row, 4)?)?);
    Ok(Some(LeadTarget::new(
        target,
        AgentBinding::new(identity, path(row.get(5)?)?),
    )))
}

pub(super) fn overview(
    connection: &Connection,
    actor: Actor,
    review_id: ReviewId,
    after: Option<RunPosition>,
    limit: u16,
) -> Result<ReviewOverview, Error> {
    let access = scope(connection, &actor)?;
    let identity = super::identity(connection, &review_id)?;
    allow_review(connection, access, &review_id, &identity)?;
    let context = page_context(
        connection,
        &actor,
        limit,
        after.as_ref().map(|row| &row.context),
    )?;
    if after.as_ref().is_some_and(|row| row.review_id != review_id) {
        return Err(Error::CursorExpired);
    }
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {ITEM_COLUMNS} {ITEM_FROM} WHERE r.review_id=?1"
    ))?;
    let mut rows = statement.query([review_id.as_str()])?;
    let mut item = queue_item(rows.next()?.ok_or(Error::NotFound)?)?;
    drop(rows);
    focus::hydrate(connection, std::iter::once(&mut item))?;

    let (time, id) = after.as_ref().map_or((i64::MAX, "~"), |position| {
        (position.started_at_ms, position.run_id.as_str())
    });
    let mut statement = connection.prepare_cached(
        "SELECT r.run_id, r.started_at_ms, r.lead_session_key, s.provider, s.native_name
         FROM runs r JOIN sessions s ON s.run_id=r.run_id AND s.session_key=r.lead_session_key
         WHERE r.review_id=?1 AND (r.started_at_ms, r.run_id) < (?2, ?3)
         ORDER BY r.started_at_ms DESC, r.run_id DESC LIMIT ?4",
    )?;
    let mut rows = statement.query(params![review_id.as_str(), time, id, limit + 1])?;
    let mut runs = Vec::new();
    while let Some(row) = rows.next()? {
        runs.push(RunSummary {
            started_at_ms: row.get(1)?,
            run_id: parse(text(row, 0)?)?,
            lead_session_key: parse(text(row, 2)?)?,
            provider: parsed(row, 3)?,
            lead_name: row.get(4)?,
        });
    }
    let next_run = if runs.len() > usize::from(limit) {
        runs.pop();
        runs.last().map(|run| RunPosition {
            context,
            review_id: review_id.clone(),
            started_at_ms: run.started_at_ms,
            run_id: run.run_id.clone(),
        })
    } else {
        None
    };
    let settings_revision = settings::revision(connection)?;
    let our_discussions = connection
        .query_row(
            "SELECT our_threads, open_threads FROM review_signals
         WHERE review_id=?1 AND settings_revision=?2 AND source_sha=?3 AND our_threads IS NOT NULL",
            params![
                review_id.as_str(),
                settings_revision.as_sqlite_integer(),
                item.source.head_sha.as_str()
            ],
            |row| {
                Ok(DiscussionCounts {
                    total: row.get(0)?,
                    open: row.get(1)?,
                })
            },
        )
        .optional()?;
    Ok(ReviewOverview {
        item,
        our_discussions,
        settings_revision,
        frontier: decisions::capture_frontier(connection, &review_id, &runs)?,
        runs,
        next_run,
    })
}

pub(super) fn run_detail(
    connection: &Connection,
    actor: Actor,
    run_id: RunId,
    after: Option<SessionPosition>,
    limit: u16,
) -> Result<RunDetail, Error> {
    let access = scope(connection, &actor)?;
    let lead = lead_for_run(connection, &run_id)?.ok_or(Error::NotFound)?;
    let source = super::identity(connection, lead.review_id())?;
    allow_review(connection, access, lead.review_id(), &source)?;
    let context = page_context(
        connection,
        &actor,
        limit,
        after.as_ref().map(|row| &row.context),
    )?;
    if after.as_ref().is_some_and(|row| row.run_id != run_id) {
        return Err(Error::CursorExpired);
    }
    let lead_metadata =
        crate::sessions::session_state::read_metadata(connection, lead.session_key().as_str())?;
    let mut statement = connection.prepare_cached(
        "SELECT s.session_key, s.parent_session_key, s.provider, s.native_id, s.cwd,
                s.native_name, coalesce(s.native_status, s.host_activity), s.native_started_at_ms,
                coalesce(s.native_model, c.model), coalesce(s.native_effort, c.effort)
         FROM sessions s LEFT JOIN claude_companions c USING(session_key)
         WHERE s.run_id=?1 AND s.session_key>?2 ORDER BY s.session_key LIMIT ?3",
    )?;
    let mut rows = statement.query(params![
        run_id.as_str(),
        after.as_ref().map_or("", |row| row.session_key.as_str()),
        limit + 1
    ])?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next()? {
        let parent = row
            .get::<_, Option<String>>(1)?
            .map(|id| parse(&id))
            .transpose()?;
        sessions.push(SessionSummary {
            session_key: parse(text(row, 0)?)?,
            parent,
            provider: parsed(row, 2)?,
            native_id: parse(text(row, 3)?)?,
            cwd: path(row.get(4)?)?,
            metadata: crate::sessions::session_state::metadata_from_row(row, 5)?,
        });
    }
    let next_session = if sessions.len() > usize::from(limit) {
        sessions.pop();
        sessions.last().map(|session| SessionPosition {
            context,
            run_id: run_id.clone(),
            session_key: session.session_key.clone(),
        })
    } else {
        None
    };
    Ok(RunDetail {
        lead,
        lead_metadata,
        sessions,
        next_session,
        launch: crate::sqlite::launches::run_launch_details(connection, &run_id)?,
        request_evidence: crate::sqlite::launches::request_evidence(connection, &run_id)?,
    })
}
