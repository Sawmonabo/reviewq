use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::transcripts::NavigationRequest;
use reviewq_protocol::api::transcripts::navigation::TranscriptPlanResponse;
use reviewq_protocol::ids::{RunId, SessionKey};
use serde::Deserialize;

use super::Entry;
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::parse;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NavRequest {
    cursor: Option<String>,
    overview_cursor: Option<String>,
    max_groups: Option<u16>,
    limit: Option<u16>,
}

pub(super) async fn navigation(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<NavRequest>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let bytes = entry
        .core
        .transcripts()
        .navigation(
            &entry.transcripts,
            actor,
            (run, session),
            NavigationRequest {
                cursor: query.cursor,
                overview_cursor: query.overview_cursor,
                max_groups: query.max_groups,
                limit: query.limit,
            },
        )
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

pub(super) async fn plan(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TranscriptPlanResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let plan = entry
        .core
        .transcripts()
        .plan(&entry.transcripts, actor, run, session)
        .await?;
    Ok(Json(plan))
}
