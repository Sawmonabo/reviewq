//! One run with its lead, a page of its sessions, its launch and its request evidence, as the
//! run page and the agent tools read it.

use reviewq_protocol::api::sessions as dto;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{AgentSessionId, PageCursor, ResourceId, RunId, SessionKey};
use reviewq_protocol::reply::Page;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::launch::{self, LaunchDetails, RequestEvidence};
use crate::providers::agents::identity::LeadTarget;
use crate::queue::{self, Context, PageContext};
use crate::rows::{parse, parsed, path, text};
use crate::sessions::session_state::{self, SessionMetadata};
use crate::sessions::{Sessions, lead_for_run, scope};
use crate::{Core, Error};

/// The scope that seals a run page's cursor. The review page's cursors share it, so a cursor
/// of one page is refused by the other as a position of another kind.
const PAGE_SCOPE: &[u8] = b"reviewq-page-v1";

/// What one read of a run holds, before it is written as the reply.
struct RunDetail {
    lead: LeadTarget,
    lead_metadata: SessionMetadata,
    sessions: Vec<SessionSummary>,
    next_session: Option<SessionPosition>,
    launch: Option<LaunchDetails>,
    request_evidence: Option<RequestEvidence>,
}

/// A run page's position as its cursor carries it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PagePosition {
    Run {
        context: Context,
        run_id: String,
        session_key: String,
    },
}

/// Where the next page of a run's sessions starts.
struct SessionPosition {
    context: PageContext,
    run_id: RunId,
    session_key: SessionKey,
}

/// One session of a run.
struct SessionSummary {
    session_key: SessionKey,
    parent: Option<SessionKey>,
    provider: ProviderId,
    agent_id: AgentSessionId,
    cwd: AbsolutePath,
    metadata: SessionMetadata,
}

impl Sessions<'_> {
    /// Run `run` with up to `limit` of its sessions, after the position `cursor` holds when
    /// one is given. The run page and `get_review` both read it.
    pub async fn run_detail(
        &self,
        actor: Actor,
        run: RunId,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<Snapshot<dto::RunDetail>, Error> {
        queue::check_limit(limit)?;
        let after = cursor
            .map(|value| open_position(self.core, value))
            .transpose()?;
        let Snapshot { value, cursor } = self
            .core
            .store()
            .read(move |tx| snapshot(tx, read(tx, actor, run, after, limit)?))
            .await?;
        Ok(Snapshot {
            value: project(self.core, value)?,
            cursor,
        })
    }
}

/// A session's metadata as the reply writes it.
fn metadata(value: SessionMetadata) -> dto::SessionMetadata {
    dto::SessionMetadata {
        name: value.name,
        status: value.status,
        started_at: value
            .started_at_ms
            .and_then(Timestamp::from_unix_milliseconds),
        model: value.model,
        effort: value.effort,
    }
}

/// The position a run page's cursor holds. A cursor that does not open, or holds another
/// page's position, is `CursorExpired`.
fn open_position(core: &Core, value: &str) -> Result<SessionPosition, Error> {
    let PagePosition::Run {
        context,
        run_id,
        session_key,
    } = core.decode_cursor(PAGE_SCOPE, value)?;
    Ok(SessionPosition {
        context: context.try_into()?,
        run_id: run_id.parse().map_err(|_| Error::InvalidRequest)?,
        session_key: session_key.parse().map_err(|_| Error::InvalidRequest)?,
    })
}

/// The read as the reply writes it, with the next page's cursor sealed.
fn project(core: &Core, value: RunDetail) -> Result<dto::RunDetail, Error> {
    let sessions = value
        .sessions
        .into_iter()
        .map(|row| {
            Ok(dto::SessionSummary {
                session_key: row.session_key,
                parent_session_key: row.parent,
                provider: row.provider,
                agent_session_id: ResourceId::new(row.agent_id.as_str())
                    .map_err(|_| Error::Internal)?,
                cwd: row.cwd.as_path().display().to_string(),
                metadata: metadata(row.metadata),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let next = value
        .next_session
        .map(|position| {
            let position = PagePosition::Run {
                context: position.context.into(),
                run_id: position.run_id.to_string(),
                session_key: position.session_key.to_string(),
            };
            PageCursor::new(&core.encode_cursor(PAGE_SCOPE, &position)?)
                .map_err(|_| Error::Internal)
        })
        .transpose()?;
    let lead = value.lead;
    Ok(dto::RunDetail {
        review_id: lead.review_id().clone(),
        run_id: lead.run_id().clone(),
        lead_session_key: lead.session_key().clone(),
        lead_agent_session_id: ResourceId::new(
            lead.binding().identity().agent_session_id().as_str(),
        )
        .map_err(|_| Error::Internal)?,
        lead_cwd: lead.binding().cwd().as_path().display().to_string(),
        lead_metadata: metadata(value.lead_metadata),
        sessions: Page::new(sessions, next).ok_or(Error::Internal)?,
        request_evidence: value
            .request_evidence
            .map(launch::project_request_evidence)
            .transpose()?,
        launch: value.launch.map(launch::project_run_launch).transpose()?,
    })
}

/// Run `run_id`, which `actor` may read, with the page of its sessions after `after`.
fn read(
    connection: &Connection,
    actor: Actor,
    run_id: RunId,
    after: Option<SessionPosition>,
    limit: u16,
) -> Result<RunDetail, Error> {
    let access = scope(connection, &actor)?;
    let lead = lead_for_run(connection, &run_id)?.ok_or(Error::NotFound)?;
    let source = queue::identity(connection, lead.review_id())?;
    queue::allow_review(connection, access, lead.review_id(), &source)?;
    let context = queue::page_context(
        connection,
        &actor,
        limit,
        after.as_ref().map(|row| &row.context),
    )?;
    if after.as_ref().is_some_and(|row| row.run_id != run_id) {
        return Err(Error::CursorExpired);
    }
    let lead_metadata = session_state::read_metadata(connection, lead.session_key().as_str())?;
    let mut statement = connection.prepare_cached(
        "SELECT s.session_key, s.parent_session_key, s.provider, s.agent_id, s.cwd,
                s.agent_name, coalesce(s.agent_status, s.state), s.agent_started_at_ms,
                coalesce(s.agent_model, c.model), coalesce(s.agent_effort, c.effort)
         FROM sessions s LEFT JOIN session_presence c USING(session_key)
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
            agent_id: parse(text(row, 3)?)?,
            cwd: path(row.get(4)?)?,
            metadata: session_state::metadata_from_row(row, 5)?,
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
        launch: launch::run_launch_details(connection, &run_id)?,
        request_evidence: launch::request_evidence(connection, &run_id)?,
    })
}
