//! The findings-ledger routes and the one handler every ledger tool call goes through. The
//! Claude plugin's bridge posts the six tool routes, the Codex hooks post `gate` and
//! `readback`, and the MCP server calls the same handler for Codex's tool calls, so a call is
//! checked, bound and answered the same way on every path.

mod cursor;
mod inputs;
mod results;

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use reviewq_core::Error;
use reviewq_core::reports::{self, CallBinding, GateRequest, HookSession, HostSession};
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::calls::{
    CallerBinding, CompactionReply, CompactionRequest, StopCheckReply, StopCheckRequest,
    ToolCallRequest,
};
use reviewq_protocol::tools::reviewing::ReviewingInput;
use reviewq_protocol::tools::reviewing::results::{
    FindingReceipt, HeldReceipt, NoteReceipt, ReadDraftReply, SubmitReceipt,
};
use reviewq_protocol::tools::validate::validate_reviewing_input;
use reviewq_protocol::tools::{TOOLS, Tool};
use serde::Serialize;
use serde_json::Value;

use crate::entry::auth::Bridge;
use crate::entry::error::ApiBytes;
use crate::entry::hosts::claude::require_companion;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

/// Largest tool route body: a 128 KiB input with its binding. The Claude bridge answers a
/// larger input itself with the validator's own refusal.
const MAX_TOOL_BODY_BYTES: usize = 160 * 1024;
/// Largest `gate` or `readback` body.
const MAX_HOOK_BODY_BYTES: usize = 4 * 1024;

/// What one ledger tool returns, serialized as that tool's result.
#[derive(Serialize)]
#[serde(untagged)]
pub(in crate::entry) enum LedgerResult {
    Finding(FindingReceipt),
    Note(NoteReceipt),
    Page(ReadDraftReply),
    Submitted(SubmitReceipt),
    Held(HeldReceipt),
}

/// The six tool routes, at `Tool::route()` under `/native/ledger/`, and the two Codex
/// hook routes. Each requires the bridge credential.
pub(in crate::entry::features) fn routes() -> Router<Arc<Entry>> {
    let router = Router::new()
        .route("/native/ledger/gate", post(gate))
        .route("/native/ledger/readback", post(read_back_route));
    let tools = TOOLS
        .into_iter()
        .filter_map(|tool| Some((tool, tool.route()?)));
    tools.fold(router, |router, (tool, route)| {
        router.route(
            &format!("/native/ledger/{route}"),
            post(
                move |State(entry): State<Arc<Entry>>,
                      bridge: Bridge,
                      headers: HeaderMap,
                      ApiBytes(bytes): ApiBytes| {
                    tool_route(entry, bridge, headers, bytes, tool)
                },
            )
            .layer(DefaultBodyLimit::max(MAX_TOOL_BODY_BYTES)),
        )
    })
}

/// Runs one ledger tool call for `binding`: checks `input` with the protocol's validator, maps
/// it to the app's request, makes the app call and maps its result.
///
/// Fails with `InvalidFields` listing every refused field, from the validator or from the
/// app, uncapped: the reply writer caps the list. A call the store cannot attribute to a
/// run's lead or a verified child fails with the app's error for it, and the app's other
/// errors pass through.
pub(in crate::entry) async fn call(
    entry: &Entry,
    binding: CallBinding,
    tool: Tool,
    input: &Value,
) -> Result<LedgerResult, ApiError> {
    let input = validate_reviewing_input(tool, input).map_err(ApiError::InvalidFields)?;
    let reports = entry.core.reports();
    let core = &entry.core;
    Ok(match input {
        ReviewingInput::SaveFinding(input) => {
            let recorded =
                reports::save_finding(&reports, binding, inputs::finding(input)?).await?;
            results::receipt(recorded.receipt)?
        }
        ReviewingInput::SetFindingOutcome(input) => {
            let recorded =
                reports::set_finding_outcome(&reports, binding, inputs::assessment(input)?).await?;
            results::receipt(recorded.receipt)?
        }
        ReviewingInput::SaveSection(input) => {
            let recorded = reports::save_section(&reports, binding, inputs::note(input)?).await?;
            results::receipt(recorded.receipt)?
        }
        ReviewingInput::ReadDraft(input) => {
            let read = inputs::read(core, input)?;
            let page = reports::read_draft(&reports, binding, read).await?;
            LedgerResult::Page(results::page(core, page)?)
        }
        ReviewingInput::SubmitReview(input) => {
            let receipt = reports::submit_review(&reports, binding, inputs::submit(input)?).await?;
            LedgerResult::Submitted(results::submit(receipt)?)
        }
        ReviewingInput::WaitForUser(input) => {
            let held = reports::wait_for_user(&reports, binding, input.question).await?;
            LedgerResult::Held(results::held(held))
        }
    })
}

/// Answers a host's stop hook with the gate's decision: a block with the reason the model
/// reads, or a release. A session that leads no review is released.
pub(in crate::entry) async fn answer_gate(
    entry: &Entry,
    request: GateRequest,
) -> Result<StopCheckReply, Error> {
    let reason = reports::gate(&entry.core.reports(), request).await?;
    Ok(reason.map_or_else(StopCheckReply::allow, StopCheckReply::block))
}

/// Answers a host's hook after compaction with the read-back text, which is empty when
/// `session` is `None` or leads no review.
pub(in crate::entry) async fn read_back(
    entry: &Entry,
    session: Option<HookSession>,
) -> Result<CompactionReply, Error> {
    let text = match session {
        Some(session) => reports::reminder::read_back(&entry.core.reports(), session).await?,
        None => None,
    };
    Ok(CompactionReply {
        text: text.unwrap_or_default(),
    })
}

/// A tool route: `{binding,input}` from the Claude plugin's bridge. Replies with the tool's
/// result, or the common error reply with `fieldErrors` for a refused input. A body that is
/// not a `LedgerRequest` is `InvalidRequest`.
async fn tool_route(
    entry: Arc<Entry>,
    bridge: Bridge,
    headers: HeaderMap,
    bytes: Bytes,
    tool: Tool,
) -> Result<Json<Success<LedgerResult>>, ApiError> {
    let request: ToolCallRequest = bridge.command(&bytes, MAX_TOOL_BODY_BYTES)?;
    let binding = claude_binding(request.binding)?;
    if let HostSession::Claude { session, .. } = &binding.session {
        require_companion(&entry, &headers, session).await?;
    }
    let result = call(&entry, binding, tool, &request.input).await?;
    Ok(Json(success(result, entry.committed()?)?))
}

/// The Claude caller the plugin proves: the linked session, the subagent's ID when one calls,
/// the tool-use ID and the active turn.
fn claude_binding(binding: CallerBinding) -> Result<CallBinding, Error> {
    Ok(CallBinding {
        session: HostSession::Claude {
            session: parse(binding.session_key.as_str())?,
            agent: binding.agent_id.map(|agent| agent.as_str().to_owned()),
        },
        call_id: binding.call_id.as_str().to_owned(),
        turn: binding
            .turn_id
            .map(|turn| parse(turn.as_str()))
            .transpose()?,
    })
}

/// `gate`: the Codex `Stop` hook asks whether the thread's turn may end.
async fn gate(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<StopCheckReply>>, ApiError> {
    let request: StopCheckRequest = bridge.command(&bytes, MAX_HOOK_BODY_BYTES)?;
    let thread = parse(request.thread_id.as_str())?;
    entry.codex_hook_reports.record(&thread);
    let request = GateRequest {
        session: HookSession::Codex(thread),
        turn: request
            .turn_id
            .map(|turn| parse(turn.as_str()))
            .transpose()?,
        stop_hook_active: request.stop_hook_active,
    };
    let reply = answer_gate(&entry, request).await?;
    Ok(Json(success(reply, entry.committed()?)?))
}

/// `readback`: the Codex `SessionStart` hook after compaction asks for the read-back.
async fn read_back_route(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<Success<CompactionReply>>, ApiError> {
    let request: CompactionRequest = bridge.command(&bytes, MAX_HOOK_BODY_BYTES)?;
    let thread = parse(request.thread_id.as_str())?;
    entry.codex_hook_reports.record(&thread);
    let session = HookSession::Codex(thread);
    let reply = read_back(&entry, Some(session)).await?;
    Ok(Json(success(reply, entry.committed()?)?))
}
