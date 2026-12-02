use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::queue::RunCardsFilter;
use reviewq_protocol::api::queue as dto;
use serde::Deserialize;

use super::error::ApiQuery as Query;
use super::{ApiError, Entry};
pub(super) use archive::list as archive;
pub(super) use queue::list as queue;
pub(super) use sprints::load as load_sprints;

mod archive;
mod queue;
mod sprints;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RunQuery {
    stage: Option<dto::RunStage>,
    reason_kind: Option<String>,
    has_agent_questions: Option<bool>,
    q: Option<String>,
    limit: Option<u16>,
    cursor: Option<String>,
}

pub(super) async fn runs(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Query(query): Query<RunQuery>,
) -> Result<Json<dto::runs::RunCardsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let filter = RunCardsFilter {
        stage: query.stage,
        reason: query.reason_kind,
        has_questions: query.has_agent_questions,
        search: query.q.unwrap_or_default(),
    };
    Ok(Json(
        entry
            .core
            .queue()
            .runs(
                actor,
                filter,
                query.limit.unwrap_or(50),
                query.cursor.as_deref(),
            )
            .await?,
    ))
}
