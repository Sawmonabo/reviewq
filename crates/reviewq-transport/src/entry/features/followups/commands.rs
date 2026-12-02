use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::events::Snapshot;
use reviewq_core::followups::{
    MonitorCommand, MonitorReceipt, MonitorRequest, MonitorState, Selection, UpdatePreferences,
    execute_monitor_command,
};
use reviewq_protocol::api::followups as dto;
use reviewq_protocol::ids::SubmissionId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::reply::Success;

use super::{project_preferences, resource};
use crate::entry::error::{ApiBytes, ApiPath as Path};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

type Receipt = Json<Success<dto::MonitorReceipt>>;

pub(in crate::entry::features) async fn save_preferences(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<dto::FollowupPreferences>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: dto::PreferencesRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let stored = entry
        .store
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

pub(in crate::entry::features) async fn configure(
    State(entry): State<Arc<Entry>>,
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

pub(in crate::entry::features) async fn pause(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    transition(&entry, &headers, &review, &bytes, MonitorCommand::Pause).await
}

pub(in crate::entry::features) async fn resume(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    transition(&entry, &headers, &review, &bytes, MonitorCommand::Resume).await
}

pub(in crate::entry::features) async fn review_now(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Receipt, ApiError> {
    if !entry.sends_allowed {
        return Err(Error::Forbidden.into());
    }
    transition(&entry, &headers, &review, &bytes, MonitorCommand::ReviewNow).await
}

async fn transition(
    entry: &Entry,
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
    entry: &Entry,
    headers: &HeaderMap,
    review: &str,
    submission: SubmissionId,
    expected: Option<Revision>,
    command: MonitorCommand,
) -> Result<Receipt, ApiError> {
    let actor = entry.auth.browser_actor(headers, true)?;
    let stored = execute(
        entry,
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

pub(in crate::entry) async fn execute(
    entry: &Entry,
    actor: Actor,
    input: MonitorRequest,
) -> Result<Snapshot<MonitorReceipt>, Error> {
    let source = entry.source.current().await?.reader;
    let source = source
        .as_ref()
        .map(|connection| connection.reviews.as_ref());
    execute_monitor_command(entry.store.as_ref(), source, actor, input).await
}

pub(in crate::entry) fn selection(thread: dto::Selection) -> Selection {
    Selection {
        discussion_id: thread.discussion_id.as_str().to_owned(),
        original_note_ids: thread
            .original_note_ids
            .into_iter()
            .map(|id| id.get())
            .collect(),
        finding_ids: thread
            .finding_ids
            .into_iter()
            .map(|id| id.as_str().to_owned())
            .collect(),
    }
}

pub(in crate::entry) fn project_receipt(
    saved: MonitorReceipt,
) -> Result<dto::MonitorReceipt, Error> {
    Ok(dto::MonitorReceipt {
        review_id: saved.review.clone(),
        submission_id: saved.submission.clone(),
        generation: saved.generation,
        state: match saved.state {
            MonitorState::Enabled => dto::MonitorState::Enabled,
            MonitorState::Paused => dto::MonitorState::Paused,
            MonitorState::Archived => dto::MonitorState::Archived,
        },
        batch_id: saved.batch_id.map(resource).transpose()?,
    })
}
