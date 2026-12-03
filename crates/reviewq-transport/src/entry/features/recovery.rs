use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use reviewq_core::Error;
use reviewq_protocol::api::sessions::recovery::{
    CancelRecovery, CancelRecoveryResponse, InterruptReceipt, InterruptRequest, InterruptResponse,
    InterruptTarget, InterruptTargetResponse, RecoveryPreferencesResponse, RecoveryStateResponse,
    SavePreferences,
};
use reviewq_protocol::ids::{RunId, SessionKey};
use serde::de::DeserializeOwned;

use crate::entry::error::{ApiBytes, ApiPath as Path};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(super) fn routes() -> Router<Arc<Entry>> {
    Router::new()
        .route("/settings/agents/recovery", get(preferences).put(save))
        .route("/runs/{run}/sessions/{session}/recovery", get(current))
        .route(
            "/runs/{run}/sessions/{session}/recovery/cancel",
            post(cancel),
        )
        .route(
            "/runs/{run}/sessions/{session}/interrupt",
            get(interrupt_target).post(interrupt),
        )
}

async fn preferences(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
) -> Result<Json<RecoveryPreferencesResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry.core.sessions().recovery_preferences(actor).await?,
    ))
}

async fn save(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<RecoveryPreferencesResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: SavePreferences = read(&bytes)?;
    Ok(Json(
        entry
            .core
            .sessions()
            .save_recovery_preferences(
                actor,
                input.expected_revision,
                input.auto_resume_codex_reviews,
            )
            .await?,
    ))
}

async fn current(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<RecoveryStateResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        entry
            .core
            .sessions()
            .recovery(actor, parse(&run)?, parse(&session)?)
            .await?,
    ))
}

async fn cancel(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<CancelRecoveryResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: CancelRecovery = read(&bytes)?;
    Ok(Json(
        entry
            .core
            .sessions()
            .cancel_recovery(
                actor,
                parse(&run)?,
                parse(&session)?,
                input.episode_id.as_str().to_owned(),
                input.expected_revision,
            )
            .await?,
    ))
}

async fn interrupt_target(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<InterruptTargetResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let turn = entry
        .core
        .sessions()
        .interrupt_target(
            actor,
            parse(&run)?,
            parse(&session)?,
            entry.core.sends_allowed(),
        )
        .await?;
    Ok(Json(success(
        InterruptTarget {
            run_id: RunId::new(&run).map_err(|_| Error::InvalidRequest)?,
            session_key: SessionKey::new(&session).map_err(|_| Error::InvalidRequest)?,
            turn_id: turn.value,
        },
        turn.cursor,
    )?))
}

async fn interrupt(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<InterruptResponse>, ApiError> {
    if !entry.core.sends_allowed() {
        return Err(Error::Unavailable.into());
    }
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: InterruptRequest = read(&bytes)?;
    let outcome = entry
        .core
        .sessions()
        .interrupt(
            actor,
            parse(&run)?,
            parse(&session)?,
            parse(input.expected_turn_id.as_str())?,
        )
        .await?;
    let receipt = InterruptReceipt {
        turn_id: input.expected_turn_id,
        state: outcome.value,
    };
    Ok(Json(success(receipt, outcome.cursor)?))
}

fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > 4096 {
        return Err(Error::PayloadTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}
