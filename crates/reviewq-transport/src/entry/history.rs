use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use drawing_hints::InlineDisplay;
use reviewq_core::transcripts::{DEFAULT_PAGE_BYTES, PageRequest};
use reviewq_protocol::api::transcripts::Direction;
use serde::Deserialize;

use super::error::{ApiPath as Path, ApiQuery as Query};
use super::pages::parse;
use super::{ApiError, Entry};
pub(super) use content::content;
pub(super) use document::{document, markdown};

mod content;
mod document;
mod drawing_hints;
mod explore;
mod live;
mod parts;
mod result;
mod search;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HistoryQuery {
    limit: Option<u16>,
    cursor: Option<String>,
    around_id: Option<String>,
    locator: Option<String>,
    direction: Option<Direction>,
}

impl From<HistoryQuery> for PageRequest {
    fn from(query: HistoryQuery) -> Self {
        Self {
            limit: query.limit,
            cursor: query.cursor,
            around_id: query.around_id,
            locator: query.locator,
            direction: query.direction,
        }
    }
}

pub(super) fn routes() -> axum::Router<Arc<Entry>> {
    use axum::routing::get;
    axum::Router::new()
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/parts",
            get(parts::read),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/navigation",
            get(explore::navigation),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/plan",
            get(explore::plan),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/result",
            get(result::read),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/stream",
            get(live::live),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/search",
            get(search::read),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/search/locate",
            get(search::locate),
        )
}

pub(super) async fn page(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let budget = if query.limit.is_some() {
        256 * 1024
    } else {
        DEFAULT_PAGE_BYTES
    };
    let (run, session) = (parse(&run)?, parse(&session)?);
    let display = InlineDisplay {
        entry: &entry,
        actor: &actor,
        run: &run,
        session: &session,
        font: super::diagrams::client_font(&headers),
    };
    let body = entry
        .core
        .transcripts()
        .page(
            &entry.transcripts,
            actor.clone(),
            (run.clone(), session.clone()),
            query.into(),
            budget,
            Some(&display),
        )
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}
