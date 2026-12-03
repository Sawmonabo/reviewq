//! The plugin's heartbeat: its session's presence, and the held message offered on it.

use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::providers::agents::services::{Polling, Presence};
use reviewq_core::sessions::{SessionActivity, SessionState};
use reviewq_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::delivery::Offer;
use super::{ClaudeCommand, ClaudeRoutes, parse, session_proof};
use crate::providers::claude::plugin_sessions::{ClaudeHost, ClaudeReport};

/// One heartbeat as the hidden command posts it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Heartbeat {
    context: ClaudeCommand,
    generation: String,
    sequence: u64,
    phase: Option<Phase>,
    has_questions: bool,
    question_id: Option<String>,
    turn_id: Option<String>,
    step: Option<u64>,
    latest_prompt_id: Option<String>,
    latest_prompt_turn_id: Option<String>,
    latest_prompt_manual: bool,
    model: Option<String>,
    effort: Option<String>,
    /// Added by the heartbeat helper, not the plugin: the process hosting the session.
    host: Option<Host>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Host {
    pid: u32,
    start_time: u64,
    boot_id: String,
    pid_namespace: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Idle,
    Working,
    Blocked,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HeartbeatResponse {
    protocol_version: u16,
    label: String,
    offer: Option<Offer>,
}

/// Records one heartbeat of the session its context names, which must carry the module's
/// proof, and answers with the session's label and, while sends are allowed, the held message
/// offered to this generation.
pub(super) async fn heartbeat(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Heartbeat = request.decode()?;
    let proof = session_proof(&request.headers)?.ok_or(Error::Unauthorized)?;
    let (lead, session) = routes.verified_context(command.context).await?;
    let activity = command.phase.map(|phase| SessionActivity {
        phase: match phase {
            Phase::Idle => SessionState::Idle,
            Phase::Working => SessionState::Working,
            Phase::Blocked => SessionState::Blocked,
            Phase::Failed => SessionState::Failed,
        },
        has_questions: command.has_questions,
    });
    let observation = ClaudeReport {
        generation: command.generation.clone(),
        sequence: command.sequence,
        activity,
        turn: command.turn_id.as_deref().map(parse).transpose()?,
        step: command.step,
        question_id: command.question_id.as_deref().map(parse).transpose()?,
        latest_prompt: command.latest_prompt_id.as_deref().map(parse).transpose()?,
        latest_prompt_turn: command
            .latest_prompt_turn_id
            .as_deref()
            .map(parse)
            .transpose()?,
        latest_prompt_manual: command.latest_prompt_manual,
        model: command.model,
        effort: command.effort,
        host: command.host.map(|host| ClaudeHost {
            pid: host.pid,
            start_time: host.start_time,
            boot_id: host.boot_id,
            pid_namespace: host.pid_namespace,
        }),
        proof,
    };
    observation.validate()?;
    let (report, steps) = observation.into_steps(lead.session_key());
    let recorded = routes.core.report(lead.clone(), report, steps).await?;
    let offer = if routes.core.sends_allowed() {
        routes
            .core
            .offer(lead, session, command.generation)
            .await?
            .map(Offer::from_offer)
            .transpose()?
    } else {
        None
    };
    reply(&HeartbeatResponse {
        protocol_version: 1,
        label: recorded.value.label,
        offer,
    })
}
