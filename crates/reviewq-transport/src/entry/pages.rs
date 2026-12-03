use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Core;
use reviewq_core::Error;
use reviewq_core::decisions::{project, project_attention};
use reviewq_core::events::Snapshot;
use reviewq_core::queue::{
    Context, MAX_QUEUE_PAGE, RunPosition, SessionPosition, project_review, provider,
};
use reviewq_protocol::api::queue::{
    ReviewOverview, ReviewOverviewResponse, ReviewSelection, ReviewSelectionResponse, RunSummary,
};
use reviewq_protocol::api::sessions::{
    RunDetail, RunDetailResponse, SessionMetadata, SessionSummary,
};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::{PageCursor, ResourceId, ReviewId, RunId};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use serde::{Deserialize, Serialize};

use super::error::{ApiPath as Path, ApiQuery as Query};
use super::{ApiError, Entry};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PageQuery {
    pub(super) limit: Option<u16>,
    pub(super) cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SelectionQuery {
    review_id: String,
    run_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PagePosition {
    Review {
        context: Context,
        review_id: String,
        started_at_ms: i64,
        run_id: String,
    },
    Run {
        context: Context,
        run_id: String,
        session_key: String,
    },
}

pub(super) async fn overview(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<ReviewOverviewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let id: ReviewId = parse(&review_id)?;
    let limit = query.limit()?;
    let core = &entry.core;
    let after = match query.position(core)? {
        None => None,
        Some(PagePosition::Review {
            context,
            review_id,
            started_at_ms,
            run_id,
        }) => Some(RunPosition {
            context: context.try_into()?,
            review_id: parse(&review_id)?,
            started_at_ms,
            run_id: parse(&run_id)?,
        }),
        _ => return Err(Error::CursorExpired.into()),
    };
    let Snapshot { value, cursor } = entry
        .core
        .queue()
        .read_review(actor.clone(), id.clone(), after, limit)
        .await?;
    let runs = value
        .runs
        .iter()
        .map(|row| {
            Ok(RunSummary {
                run_id: row.run_id.clone(),
                lead_session_key: row.lead_session_key.clone(),
                provider: provider(row.provider),
                started_at: Timestamp::from_unix_milliseconds(row.started_at_ms),
                lead_name: row.lead_name.clone(),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let next = value
        .next_run
        .map(|pos| {
            encode_page(
                core,
                PagePosition::Review {
                    context: pos.context.into(),
                    review_id: pos.review_id.to_string(),
                    started_at_ms: pos.started_at_ms,
                    run_id: pos.run_id.to_string(),
                },
            )
        })
        .transpose()?;
    let attention = project_attention(&value.frontier)?;
    let checkpoint =
        core.decisions()
            .remember_checkpoint(actor, id, value.settings_revision, value.frontier)?;
    let data = ReviewOverview {
        review: project_review(&value.item)?,
        our_discussions: value
            .our_discussions
            .map(|value| {
                Ok::<_, Error>(reviewq_protocol::api::queue::DiscussionCounts {
                    total: count(u64::from(value.total))?,
                    open: value.open.map(|n| count(u64::from(n))).transpose()?,
                })
            })
            .transpose()?,
        web_url: value.item.source.web_url()?,
        decision_revision: value.item.decision.revision,
        decision: Some(project(&value.item.decision)?),
        attention: Some(attention),
        settings_revision: value.settings_revision,
        checkpoint_id: Some(checkpoint),
        runs: Page::new(runs, next).ok_or(Error::Internal)?,
    };
    Ok(Json(success(data, cursor)?))
}

pub(super) async fn run(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<RunDetailResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(read_run(&entry, actor, parse(&run_id)?, query).await?))
}

pub(super) async fn read_run(
    entry: &Entry,
    actor: reviewq_core::actor::Actor,
    id: RunId,
    query: PageQuery,
) -> Result<RunDetailResponse, Error> {
    let limit = query.limit()?;
    let core = &entry.core;
    let after = match query.position(core)? {
        None => None,
        Some(PagePosition::Run {
            context,
            run_id,
            session_key,
        }) => Some(SessionPosition {
            context: context.try_into()?,
            run_id: parse(&run_id)?,
            session_key: parse(&session_key)?,
        }),
        _ => return Err(Error::CursorExpired),
    };
    let Snapshot { value, cursor } = entry.core.queue().read_run(actor, id, after, limit).await?;
    let sessions = value
        .sessions
        .iter()
        .map(|row| {
            Ok(SessionSummary {
                session_key: row.session_key.clone(),
                parent_session_key: row.parent.clone(),
                provider: provider(row.provider),
                agent_session_id: ResourceId::new(row.native_id.as_str())
                    .map_err(|_| Error::Internal)?,
                cwd: row.cwd.as_path().display().to_string(),
                metadata: session_metadata(&row.metadata),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let next = value
        .next_session
        .map(|pos| {
            encode_page(
                core,
                PagePosition::Run {
                    context: pos.context.into(),
                    run_id: pos.run_id.to_string(),
                    session_key: pos.session_key.to_string(),
                },
            )
        })
        .transpose()?;
    let data = RunDetail {
        review_id: value.lead.review_id().clone(),
        run_id: value.lead.run_id().clone(),
        lead_session_key: value.lead.session_key().clone(),
        lead_agent_session_id: ResourceId::new(
            value.lead.binding().identity().native_id().as_str(),
        )
        .map_err(|_| Error::Internal)?,
        lead_cwd: value.lead.binding().cwd().as_path().display().to_string(),
        lead_metadata: session_metadata(&value.lead_metadata),
        sessions: Page::new(sessions, next).ok_or(Error::Internal)?,
        request_evidence: value
            .request_evidence
            .map(reviewq_core::launch::project_request_evidence)
            .transpose()?,
        launch: value
            .launch
            .map(reviewq_core::launch::project_run_launch)
            .transpose()?,
    };
    success(data, cursor)
}

fn session_metadata(value: &reviewq_core::sessions::SessionMetadata) -> SessionMetadata {
    SessionMetadata {
        name: value.name.clone(),
        status: value.status.clone(),
        started_at: value
            .started_at_ms
            .and_then(Timestamp::from_unix_milliseconds),
        model: value.model.clone(),
        effort: value.effort.clone(),
    }
}

pub(super) async fn resolve(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Query(query): Query<SelectionQuery>,
) -> Result<Json<ReviewSelectionResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let review_id = parse(&query.review_id)?;
    let run_id = query.run_id.as_deref().map(parse).transpose()?;
    let Snapshot { value, cursor } = entry
        .core
        .sessions()
        .resolve_selection(actor, review_id, run_id)
        .await?;
    let review_id = value.review_id().clone();
    let data = if let Some(lead) = value.lead() {
        ReviewSelection::WithLead {
            review_id,
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
        }
    } else {
        ReviewSelection::WithoutLead {
            review_id,
            run_id: (),
            lead_session_key: (),
        }
    };
    Ok(Json(success(data, cursor)?))
}

pub(super) fn success<T>(data: T, cursor: EventCursor) -> Result<Success<T>, Error> {
    Ok(Success { data, cursor })
}

pub(super) fn parse<T: std::str::FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}

pub(super) fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}

impl PageQuery {
    fn limit(&self) -> Result<u16, Error> {
        let limit = self.limit.unwrap_or(50);
        (1..=MAX_QUEUE_PAGE)
            .contains(&limit)
            .then_some(limit)
            .ok_or(Error::InvalidRequest)
    }

    fn position(&self, core: &Core) -> Result<Option<PagePosition>, Error> {
        self.cursor
            .as_deref()
            .map(|value| decode_page(core, value))
            .transpose()
    }
}

fn encode_page(core: &Core, position: PagePosition) -> Result<PageCursor, Error> {
    PageCursor::new(&core.encode_cursor(b"reviewq-page-v1", &position)?)
        .map_err(|_| Error::Internal)
}

fn decode_page(core: &Core, value: &str) -> Result<PagePosition, Error> {
    core.decode_cursor(b"reviewq-page-v1", value)
}
