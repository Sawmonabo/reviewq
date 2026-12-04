//! The plugin's heartbeat: its session's presence, the held message offered on it, and the
//! stop it is named, which it reports on in its next heartbeats until a reply names it no more.

use std::time::Instant;

use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::providers::agents::services::{Polling, Presence};
use reviewq_core::sessions::interrupt::{StopReport, StoppedBy};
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
    /// The plugin's report on the stop a reply named; a plugin without the stop never sends it.
    interrupt: Option<InterruptReport>,
}

/// How the stop of `turn_id` ended in the session.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InterruptReport {
    turn_id: String,
    end: TurnEnd,
}

/// Claude Code's own reason a turn completed, or the plugin's word that the turn was not
/// running or that its stop call was refused.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TurnEnd {
    Aborted,
    Answer,
    Refusal,
    Error,
    NotRunning,
    Refused,
    /// Named a stop, the plugin has no report on it yet.
    Pending,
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
    /// The open stop this generation is named; absent when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    interrupt: Option<NamedStop>,
}

/// A stop the plugin is named.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NamedStop {
    turn_id: String,
}

/// Records one heartbeat of the session its context names, which must carry the module's
/// proof, and answers with the session's label, while sends are allowed the held message
/// offered to this generation, and the open stop it is named. A refused stop call, or a plugin
/// that cannot report on a stop, has the whole session's stop sent again, after the reply.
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
    // A plugin that sends a report, or that it has none yet, can report on a stop.
    let reported = command.interrupt.is_some();
    let stop = command
        .interrupt
        .map(|report| {
            let end = match report.end {
                TurnEnd::Aborted => StoppedBy::Stop,
                TurnEnd::Answer | TurnEnd::Refusal | TurnEnd::Error | TurnEnd::NotRunning => {
                    StoppedBy::TurnEnd
                }
                TurnEnd::Refused => StoppedBy::Refusal,
                TurnEnd::Pending => return Ok(None),
            };
            Ok::<_, Error>(Some(StopReport {
                turn: parse(&report.turn_id)?,
                end,
            }))
        })
        .transpose()?
        .flatten();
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
        stop,
    };
    observation.validate()?;
    let (report, steps) = observation.into_steps(lead.session_key());
    let recorded = routes.core.report(lead.clone(), report, steps).await?;
    let interrupt = recorded.value.interrupt.as_ref().map(|guard| NamedStop {
        turn_id: guard.claim().turn.to_string(),
    });
    if let Some(claude) = routes.claude.clone() {
        match recorded.value.interrupt {
            Some(guard) => {
                let silent = claude.stops.named(
                    lead.session_key(),
                    &command.generation,
                    &guard.claim().turn,
                    command.sequence,
                    reported,
                    Instant::now(),
                );
                // A plugin that refused the stop, or cannot report on it, has the whole
                // session's stop sent again.
                if recorded.value.refused || silent {
                    tokio::spawn(async move { claude.send_stop_again(guard).await });
                }
            }
            None => claude.stops.unnamed(lead.session_key()),
        }
    }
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
        interrupt,
    })
}
