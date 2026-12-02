use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::Response;
use reviewq_core::Error;
use reviewq_protocol::api::followups as dto;
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::entry::error::{ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(super) use commands::{configure, pause, resume, review_now, save_preferences};
pub(in crate::entry) use commands::{execute, project_receipt, selection};

mod commands;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AssessmentQuery {
    limit: Option<u16>,
    cursor: Option<String>,
    through_batch_id: Option<ResourceId>,
    batch_id: Option<ResourceId>,
}

pub(super) async fn preferences(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
) -> Result<Json<Success<dto::FollowupPreferences>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let value = entry.core.followups().preferences(actor).await?;
    Ok(Json(success(value.value, value.cursor)?))
}

pub(super) async fn enrollment(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
) -> Result<Json<Success<dto::Enrollment>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry
        .core
        .followups()
        .enrollment(actor, parse(&review)?)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(super) async fn results(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<dto::ResultsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry
        .core
        .followups()
        .results(actor, &review, query.limit, query.cursor)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

pub(super) async fn assessments(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let bytes = entry
        .core
        .followups()
        .assessments(
            actor,
            &review,
            query.limit,
            query.cursor,
            query.through_batch_id,
            query.batch_id,
        )
        .await?;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(bytes))
        .map_err(|_| Error::Internal.into())
}

fn resource(value: impl AsRef<str>) -> Result<ResourceId, Error> {
    ResourceId::new(value.as_ref()).map_err(|_| Error::Internal)
}
