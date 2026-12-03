//! The agent session routes: the browser's registration of a session, its terminal, its
//! questions and messages, and its recovery and interrupt.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use reviewq_core::Error;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::sessions::messages::project;
use reviewq_core::sessions::{MessageBody, Registration, Submission};
use reviewq_protocol::api::sessions::messages::MessageHistoryPage;
use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::sessions::recovery::{
    CancelRecovery, CancelRecoveryResponse, InterruptReceipt, InterruptRequest, InterruptResponse,
    InterruptTarget, InterruptTargetResponse, RecoveryPreferencesResponse, RecoveryStateResponse,
    SavePreferences,
};
use reviewq_protocol::api::sessions::{
    DeliveryReceiptResponse, HostProviderDto, RegisterSessionRequest, RegisteredSession,
    RegisteredSessionResponse, SendMessageRequest, TerminalResponse,
};
use reviewq_protocol::ids::{AgentSessionId, RunId, SessionKey};
use reviewq_protocol::reply::Success;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{
    ApiBytes, ApiJson, ApiPath as Path, ApiQuery as Query, BrowserRead, BrowserWrite,
};
use crate::http::reply::{parse, success};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageQuery {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Address {
    request_id: Option<String>,
}

pub(crate) fn recovery_routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route(
            "/settings/agents/recovery",
            get(recovery_preferences).put(save_recovery_preferences),
        )
        .route("/runs/{run}/sessions/{session}/recovery", get(recovery))
        .route(
            "/runs/{run}/sessions/{session}/recovery/cancel",
            post(cancel_recovery),
        )
        .route(
            "/runs/{run}/sessions/{session}/interrupt",
            get(interrupt_target).post(interrupt),
        )
}

async fn recovery_preferences(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
) -> Result<Json<RecoveryPreferencesResponse>, ApiError> {
    Ok(Json(
        entry.core.sessions().recovery_preferences(actor).await?,
    ))
}

async fn save_recovery_preferences(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<RecoveryPreferencesResponse>, ApiError> {
    let input: SavePreferences = read_capped(&bytes)?;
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

async fn recovery(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<RecoveryStateResponse>, ApiError> {
    Ok(Json(
        entry
            .core
            .sessions()
            .recovery(actor, parse(&run)?, parse(&session)?)
            .await?,
    ))
}

async fn cancel_recovery(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<CancelRecoveryResponse>, ApiError> {
    let input: CancelRecovery = read_capped(&bytes)?;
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
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<InterruptTargetResponse>, ApiError> {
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
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<InterruptResponse>, ApiError> {
    if !entry.core.sends_allowed() {
        return Err(Error::Unavailable.into());
    }
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input: InterruptRequest = read_capped(&bytes)?;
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

fn read_capped<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > 4096 {
        return Err(Error::PayloadTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}

pub(crate) async fn register(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<RegisteredSessionResponse>, ApiError> {
    if bytes.len() > 4096 {
        return Err(Error::PayloadTooLarge.into());
    }
    let input: RegisterSessionRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let review_id = parse(input.review_id.as_str())?;
    let native: AgentSessionId = parse(input.agent_session_id.as_str())?;
    let provider = match input.provider {
        HostProviderDto::Codex => HostProvider::Codex,
        HostProviderDto::Claude => HostProvider::Claude,
    };
    let registered = entry
        .core
        .sessions()
        .register(actor, review_id, provider, native)
        .await?;
    let Registration { lead, checkout } = registered.value;
    Ok(Json(success(
        RegisteredSession {
            review_id: input.review_id,
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
            provider: input.provider,
            agent_session_id: input.agent_session_id,
            cwd: lead
                .binding()
                .cwd()
                .as_path()
                .to_string_lossy()
                .into_owned(),
            review_checkout: checkout,
        },
        registered.cursor,
    )?))
}

pub(crate) async fn send_message(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path((run, session)): Path<(String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<(StatusCode, Json<DeliveryReceiptResponse>), ApiError> {
    if !entry.core.sends_allowed() {
        return Err(Error::Forbidden.into());
    }
    let input: SendMessageRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let result = entry
        .core
        .sessions()
        .send_to_lead(
            actor,
            parse(&run)?,
            Some(parse(&session)?),
            parse(input.submission_id.as_str())?,
            MessageBody::new(input.text.as_str())?,
            None,
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(project(result)?)))
}

pub(crate) async fn message(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session, submission)): Path<(String, String, String)>,
) -> Result<Json<DeliveryReceiptResponse>, ApiError> {
    let result = entry
        .core
        .sessions()
        .receipt(actor, parse(&run)?, parse(&session)?, parse(&submission)?)
        .await?;
    Ok(Json(project(result)?))
}

pub(crate) async fn messages(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<MessageQuery>,
) -> Result<Json<Success<MessageHistoryPage>>, ApiError> {
    let page = entry
        .core
        .sessions()
        .messages(
            actor,
            parse(&run)?,
            parse(&session)?,
            query.limit,
            query.cursor.as_deref(),
        )
        .await?;
    Ok(Json(page))
}

pub(crate) async fn questions(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<Address>,
) -> Result<Json<dto::FormsResponse>, ApiError> {
    let forms = entry
        .core
        .sessions()
        .questions(actor, parse(&run)?, parse(&session)?, query.request_id)
        .await?;
    Ok(Json(success(forms.value, forms.cursor)?))
}

pub(crate) async fn answer_question(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path((run, session, request)): Path<(String, String, String)>,
    ApiJson(input): ApiJson<dto::Answer>,
) -> Result<Json<dto::AnswerResponse>, ApiError> {
    let (run, session) = (parse(&run)?, parse(&session)?);
    let submission = Submission {
        request,
        id: parse(input.submission_id.as_str())?,
        answers: input.answers,
        address: Some((
            parse(input.turn_id.as_str())?,
            parse(input.item_id.as_str())?,
        )),
    };
    let form = entry
        .core
        .sessions()
        .answer_question(actor, run, session, submission)
        .await?;
    Ok(Json(success(form.value, form.cursor)?))
}

pub(crate) async fn terminal(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TerminalResponse>, ApiError> {
    resolve_terminal(&entry, &headers, run, session, false).await
}

pub(crate) async fn open_terminal(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TerminalResponse>, ApiError> {
    resolve_terminal(&entry, &headers, run, session, true).await
}

async fn resolve_terminal(
    entry: &ApiState,
    headers: &HeaderMap,
    run: String,
    session: String,
    open: bool,
) -> Result<Json<TerminalResponse>, ApiError> {
    let actor = entry.auth.browser_actor(headers, open)?;
    let found = entry
        .core
        .sessions()
        .terminal(actor, parse(&run)?, parse(&session)?, open)
        .await?;
    Ok(Json(success(found.value, found.cursor)?))
}
