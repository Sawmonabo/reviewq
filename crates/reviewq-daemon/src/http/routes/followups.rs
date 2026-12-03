//! The follow-up routes: the preferences, a review's enrollment and its changes, and the
//! results and assessments.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use reviewq_core::Error;
use reviewq_core::followups::{
    MonitorCommand, MonitorRequest, UpdatePreferences, project_preferences, project_receipt,
    selection,
};
use reviewq_protocol::api::followups::{self as dto, MonitorState};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ResourceId, SubmissionId};
use reviewq_protocol::reply::Success;
use serde::Deserialize;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{
    ApiBytes, ApiJson, ApiPath as Path, ApiQuery as Query, BrowserRead, BrowserWrite,
};
use crate::http::reply::{parse, success};

type Receipt = Json<Success<dto::MonitorReceipt>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssessmentQuery {
    limit: Option<u16>,
    cursor: Option<String>,
    through_batch_id: Option<ResourceId>,
    batch_id: Option<ResourceId>,
}

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route(
            "/followups/preferences",
            get(preferences).put(save_preferences),
        )
        .route(
            "/reviews/{review_id}/followups/configure",
            post(configure).layer(DefaultBodyLimit::max(512 * 1024)),
        )
        .route("/reviews/{review_id}/followups/pause", post(pause))
        .route("/reviews/{review_id}/followups/resume", post(resume))
        .route(
            "/reviews/{review_id}/followups/review-now",
            post(review_now),
        )
        .route("/reviews/{review_id}/followups", get(enrollment))
        .route("/reviews/{review_id}/followups/results", get(results))
        .route(
            "/reviews/{review_id}/followups/assessments",
            get(assessments),
        )
}

async fn preferences(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
) -> Result<Json<Success<dto::FollowupPreferences>>, ApiError> {
    let value = entry.core.followups().preferences(actor).await?;
    Ok(Json(success(value.value, value.cursor)?))
}

async fn enrollment(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
) -> Result<Json<Success<dto::Enrollment>>, ApiError> {
    let stored = entry
        .core
        .followups()
        .enrollment(actor, parse(&review)?)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn results(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<dto::ResultsResponse>, ApiError> {
    let stored = entry
        .core
        .followups()
        .results(actor, &review, query.limit, query.cursor)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn assessments(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Response, ApiError> {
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

async fn save_preferences(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiJson(input): ApiJson<dto::PreferencesRequest>,
) -> Result<Json<Success<dto::FollowupPreferences>>, ApiError> {
    let stored = entry
        .core
        .followups()
        .save_preferences(
            actor,
            UpdatePreferences {
                submission: parse(input.submission_id.as_str())?,
                expected_revision: input.expected_revision,
                automatic: input.automatic,
                concurrency: input.auto_review_concurrency,
            },
        )
        .await?;
    Ok(Json(success(
        project_preferences(stored.value)?,
        stored.cursor,
    )?))
}

async fn configure(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    let input: dto::ConfigureRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let state = match input.state {
        dto::EnrollmentState::Enabled => MonitorState::Enabled,
        dto::EnrollmentState::Paused => MonitorState::Paused,
    };
    let selections = input.threads.into_iter().map(selection).collect();
    respond(
        &entry,
        &headers,
        &review,
        input.submission_id,
        input.expected_generation,
        MonitorCommand::Configure {
            run: parse(input.run_id.as_str())?,
            state,
            selections,
        },
    )
    .await
}

async fn pause(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    transition(&entry, &headers, &review, &bytes, MonitorCommand::Pause).await
}

async fn resume(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    transition(&entry, &headers, &review, &bytes, MonitorCommand::Resume).await
}

async fn review_now(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    if !entry.core.sends_allowed() {
        return Err(Error::Forbidden.into());
    }
    transition(&entry, &headers, &review, &bytes, MonitorCommand::ReviewNow).await
}

async fn transition(
    entry: &ApiState,
    headers: &HeaderMap,
    review: &str,
    bytes: &[u8],
    command: MonitorCommand,
) -> Result<Receipt, ApiError> {
    let input: dto::MonitorRequest =
        serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)?;
    respond(
        entry,
        headers,
        review,
        input.submission_id,
        input.expected_generation,
        command,
    )
    .await
}

async fn respond(
    entry: &ApiState,
    headers: &HeaderMap,
    review: &str,
    submission: SubmissionId,
    expected: Option<Revision>,
    command: MonitorCommand,
) -> Result<Receipt, ApiError> {
    let actor = entry.auth.browser_actor(headers, true)?;
    let stored = entry
        .core
        .followups()
        .execute(
            actor,
            MonitorRequest {
                review: parse(review)?,
                submission: parse(submission.as_str())?,
                expected_generation: expected,
                command,
                original: None,
            },
        )
        .await?;
    Ok(Json(success(
        project_receipt(stored.value)?,
        stored.cursor,
    )?))
}
