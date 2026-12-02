use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use reviewq_core::access::AppError;
use reviewq_core::hosts::recovery as app;
use reviewq_protocol::api::sessions::recovery::{
    CancelRecovery, CancelRecoveryResponse, Episode, InterruptReceipt, InterruptRequest,
    InterruptResponse, InterruptTarget, InterruptTargetResponse, RecoveryPreferences,
    RecoveryPreferencesResponse, RecoveryStateResponse, SavePreferences,
};
use reviewq_protocol::api::sessions::{InterruptOutcome, RecoveryState};
use reviewq_protocol::ids::{ResourceId, RunId, SessionKey};
use reviewq_protocol::timestamp::Timestamp;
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
    let stored = entry.store.recovery_preferences(actor).await?;
    Ok(Json(success(project(stored.value)?, stored.cursor)?))
}

async fn save(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<RecoveryPreferencesResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: SavePreferences = read(&bytes)?;
    let stored = entry
        .store
        .save_recovery_preferences(
            actor,
            input.expected_revision,
            input.auto_resume_codex_reviews,
        )
        .await?;
    Ok(Json(success(project(stored.value)?, stored.cursor)?))
}

async fn current(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<RecoveryStateResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry
        .store
        .recovery_state(actor, parse(&run)?, parse(&session)?)
        .await?;
    Ok(Json(success(
        stored.value.map(episode).transpose()?,
        stored.cursor,
    )?))
}

async fn cancel(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<CancelRecoveryResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: CancelRecovery = read(&bytes)?;
    let stored = entry
        .store
        .cancel_recovery(
            actor,
            parse(&run)?,
            parse(&session)?,
            input.episode_id.as_str().to_owned(),
            input.expected_revision,
        )
        .await?;
    Ok(Json(success(episode(stored.value)?, stored.cursor)?))
}

async fn interrupt_target(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<InterruptTargetResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry
        .store
        .interrupt_target(actor, parse(&run)?, parse(&session)?)
        .await?;
    let turn = match (entry.sends_allowed, stored.value) {
        (true, Some(app::ManagedInterruptTarget::Codex(lead))) => match &entry.host {
            Some(host) => host.interruptible_turn(lead).await?,
            None => None,
        },
        (true, Some(app::ManagedInterruptTarget::Claude(turn)))
            if entry.claude_interrupt.is_some() =>
        {
            Some(turn)
        }
        _ => None,
    };
    Ok(Json(success(
        InterruptTarget {
            run_id: RunId::new(&run).map_err(|_| AppError::InvalidRequest)?,
            session_key: SessionKey::new(&session).map_err(|_| AppError::InvalidRequest)?,
            turn_id: turn,
        },
        stored.cursor,
    )?))
}

async fn interrupt(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<InterruptResponse>, ApiError> {
    if !entry.sends_allowed {
        return Err(AppError::Unavailable.into());
    }
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: InterruptRequest = read(&bytes)?;
    let claim = entry
        .store
        .claim_interrupt(
            actor,
            parse(&run)?,
            parse(&session)?,
            parse(input.expected_turn_id.as_str())?,
        )
        .await?;
    let state = if claim.acquired {
        let observed = if claim.claude_job.is_some() {
            let guard = app::InterruptGuard::new(entry.store.clone(), claim.clone());
            match entry.claude_interrupt.as_ref() {
                Some(host) => host
                    .interrupt_job(guard)
                    .await
                    .unwrap_or(app::InterruptState::Deferred),
                None => app::InterruptState::Deferred,
            }
        } else if let Some(host) = entry.host.as_ref() {
            host.interrupt_managed(claim.target.clone(), claim.turn.clone())
                .await
                .unwrap_or(app::InterruptState::Deferred)
        } else {
            app::InterruptState::Deferred
        };
        entry.store.finish_interrupt(claim, observed).await?
    } else if matches!(
        claim.state,
        app::InterruptState::Uncertain | app::InterruptState::Reserved
    ) && stopped_job(&entry, &claim).await
    {
        entry
            .store
            .finish_interrupt(claim, app::InterruptState::Interrupted)
            .await?
    } else {
        reviewq_core::events::Snapshot {
            value: claim.state,
            cursor: claim.cursor,
        }
    };
    let receipt = InterruptReceipt {
        turn_id: input.expected_turn_id,
        state: match state.value {
            app::InterruptState::Interrupted => InterruptOutcome::Interrupted,
            app::InterruptState::Rejected => InterruptOutcome::Rejected,
            app::InterruptState::Deferred => InterruptOutcome::Deferred,
            _ => InterruptOutcome::Uncertain,
        },
    };
    Ok(Json(success(receipt, state.cursor)?))
}

async fn stopped_job(entry: &Entry, claim: &app::InterruptClaim) -> bool {
    if claim.claude_job.is_some() {
        match entry.claude_interrupt.as_ref() {
            Some(host) => host
                .observe_stopped_job(claim.clone())
                .await
                .unwrap_or(false),
            None => false,
        }
    } else if let Some(host) = entry.host.as_ref() {
        host.observe_interrupt(claim.target.clone(), claim.turn.clone())
            .await
            .unwrap_or(false)
    } else {
        false
    }
}

fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, AppError> {
    if bytes.len() > 4096 {
        return Err(AppError::PayloadTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| AppError::InvalidRequest)
}
fn project(value: app::Preferences) -> Result<RecoveryPreferences, AppError> {
    Ok(RecoveryPreferences {
        revision: value.revision,
        auto_resume_codex_reviews: value.automatic,
    })
}
pub(in crate::entry) fn episode(value: app::Episode) -> Result<Episode, AppError> {
    use app::{RecoveryKind as Kind, RecoveryState as Status};
    Ok(Episode {
        episode_id: ResourceId::new(&value.id).map_err(|_| AppError::Internal)?,
        revision: value.revision,
        failed_turn_id: value.turn.clone(),
        kind: match value.kind {
            Kind::UsageLimit => reviewq_protocol::api::sessions::Kind::UsageLimit,
            Kind::ModelCapacity => reviewq_protocol::api::sessions::Kind::ModelCapacity,
            Kind::Access => reviewq_protocol::api::sessions::Kind::Access,
        },
        state: match value.state {
            Status::Disabled => RecoveryState::Disabled,
            Status::Waiting => RecoveryState::Waiting,
            Status::Queued => RecoveryState::Queued,
            Status::Started => RecoveryState::Started,
            Status::Uncertain => RecoveryState::Uncertain,
            Status::Cancelled => RecoveryState::Cancelled,
            Status::Complete => RecoveryState::Complete,
        },
        reason: value.reason,
        next_attempt_at: if matches!(
            (value.kind, value.state),
            (Kind::ModelCapacity, Status::Waiting)
        ) {
            value.due_at_ms.and_then(Timestamp::from_unix_milliseconds)
        } else {
            None
        },
    })
}
