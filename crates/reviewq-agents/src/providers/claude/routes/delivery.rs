//! The plugin's delivery check before it hands a held message over, and its hook events: how
//! its send ended, its turns, its subagents, and the events of Claude Code's own hooks.

use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::providers::agents::services::{
    Polling, Presence, ReportCallbacks, SessionCallbacks,
};
use reviewq_core::sessions::{
    HookSession, LeaseAck, LeaseOffer, LeaseOutcome, ObservedInput, PresenceEvent, SessionActivity,
    SessionMetadata, SessionState, TurnResult,
};
use reviewq_core::{Error, Result};
use reviewq_protocol::tools::calls::StopCheckReply;
use reviewq_utils::fs::AbsolutePath;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::tools::read_back;
use super::{ClaudeCommand, ClaudeRoutes, parse};
use crate::providers::claude::plugin_sessions;
use crate::providers::claude::provider::ClaudeChild;

/// A held message offered to one generation of the plugin, as the heartbeat answers it and
/// the plugin names it back. A plugin of any version is read: only these fields are taken.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Offer {
    delivery_id: String,
    fence: u64,
    generation: String,
}

impl Offer {
    pub(super) fn from_offer(value: LeaseOffer) -> Result<Self, Error> {
        if value.fence.get() > 9_007_199_254_740_991 {
            return Err(Error::Internal);
        }
        Ok(Self {
            delivery_id: value.id.to_string(),
            fence: value.fence.get(),
            generation: value.generation,
        })
    }

    fn checked(self) -> Result<LeaseOffer, Error> {
        Ok(LeaseOffer {
            id: parse(&self.delivery_id)?,
            fence: self.fence.try_into().map_err(|_| Error::InvalidRequest)?,
            generation: self.generation,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Check {
    context: ClaudeCommand,
    offer: Offer,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Effect {
    text: String,
    report_context: Option<String>,
    settings: Option<Settings>,
}

#[derive(Serialize)]
struct Settings {
    model: String,
    effort: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryHook {
    context: ClaudeCommand,
    offer: Offer,
    outcome: Outcome,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TurnHook {
    context: ClaudeCommand,
    generation: String,
    turn_id: String,
    normal: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChildHook {
    context: ClaudeCommand,
    child_id: String,
    generation: String,
    sequence: u64,
    parent_id: Option<String>,
    child_cwd: std::path::PathBuf,
    status: ChildStatus,
    name: Option<String>,
    started_at_ms: Option<i64>,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChildStatus {
    Pending,
    Running,
    Waiting,
    Idle,
    Completed,
    Failed,
    Killed,
}

impl ChildStatus {
    fn facts(self) -> (&'static str, SessionState) {
        match self {
            Self::Pending => ("pending", SessionState::Working),
            Self::Running => ("running", SessionState::Working),
            Self::Waiting => ("waiting", SessionState::Blocked),
            Self::Idle => ("idle", SessionState::Idle),
            Self::Completed => ("completed", SessionState::Idle),
            Self::Failed => ("failed", SessionState::Failed),
            Self::Killed => ("killed", SessionState::Idle),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassicHook {
    context: ClaudeCommand,
    classic: Classic,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Classic {
    PermissionPending,
    /// Claude's `MessageDisplay` hook, for the first or the last chunk of a message.
    Display,
    /// Claude's `Stop` hook. Answered with the gate's reply; `stopHookActive` is the hook
    /// input's `stop_hook_active`, true when this stop follows a block.
    Stopping {
        #[serde(rename = "stopHookActive")]
        stop_hook_active: bool,
    },
    /// Claude's `SessionStart` hook after compaction. Answered with the read-back.
    Compacted,
    Disconnected {
        generation: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Hook {
    Delivery(DeliveryHook),
    Turn(TurnHook),
    Child(ChildHook),
    Classic(ClassicHook),
}

impl Hook {
    /// Every event but a delivery's outcome only observes the session or answers it, and
    /// sends nothing to it, so it is answered even while sends are off, as in validation, where
    /// heartbeats are recorded too.
    fn sends_nothing(&self) -> bool {
        !matches!(self, Self::Delivery(_))
    }
}

/// How the plugin's send of an offer ended. Any other kind, such as the `uncertain` an earlier
/// plugin still loaded in a session reports, says nothing: ReviewQ's own read of the
/// transcript settles that offer.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Outcome {
    Deferred,
    Dropped,
    Started {
        origin: String,
        #[serde(rename = "entryId")]
        entry_id: String,
        #[serde(rename = "turnId")]
        turn_id: String,
    },
    #[serde(other)]
    Unreported,
}

/// The plugin's check before it hands the offered message over: the message, its report
/// reference and its settings, when the lead may still take it.
pub(super) async fn check(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Check = request.decode()?;
    if !routes.core.sends_allowed() {
        return Err(Error::Unavailable);
    }
    let (lead, session) = routes.verified_context(command.context).await?;
    routes
        .proof
        .require(&request.headers, lead.session_key())
        .await?;
    let offer = command.offer.checked()?;
    let message = routes.core.authorize(lead, session, offer).await?;
    reply(&Effect {
        text: message.text.as_str().to_owned(),
        report_context: message.report_context,
        settings: message.settings.map(|ready| Settings {
            model: ready.model,
            effort: ready.effort,
        }),
    })
}

/// The Claude plugin's hook events. Replies `{data:null}`, except `stopping`, which gets the
/// gate's `StopCheckReply`, and `compacted`, which gets the read-back's `ReadbackReply`. A session
/// that leads no review gets `{block:false}` and an empty text for those two.
pub(super) async fn hook(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Hook = request.decode()?;
    if !routes.core.sends_allowed() && !command.sends_nothing() {
        return Err(Error::Unavailable);
    }
    let headers = &request.headers;
    let command = match command {
        Hook::Delivery(delivery) => delivery,
        Hook::Classic(call) => {
            let event = match call.classic {
                Classic::Stopping { stop_hook_active } => {
                    return gate_hook(routes, &call.context, stop_hook_active).await;
                }
                Classic::Compacted => return read_back_hook(routes, &call.context).await,
                Classic::PermissionPending => None,
                Classic::Disconnected { generation } => {
                    Some(PresenceEvent::Disconnected { generation })
                }
                Classic::Display => Some(PresenceEvent::Display),
            };
            let (lead, _) = routes.verified_context(call.context).await?;
            // Claude Code runs the plugin's command hooks as processes that cannot hold the
            // module's proof, so only the module's own disconnect must carry it.
            if matches!(event, Some(PresenceEvent::Disconnected { .. })) {
                routes.proof.require(headers, lead.session_key()).await?;
            }
            match event {
                Some(event) => routes.core.event(lead, event).await?,
                None => {
                    let write = plugin_sessions::permission(lead.session_key());
                    routes.core.permission(lead, write).await?;
                }
            }
            return reply(&());
        }
        Hook::Child(child) => {
            let (root, history) = routes.verified_context(child.context).await?;
            routes.proof.require(headers, root.session_key()).await?;
            let claude = routes.present()?;
            let (status, phase) = child.status.facts();
            let proof = claude
                .prove_child(
                    history,
                    ClaudeChild {
                        id: parse(&child.child_id)?,
                        generation: child.generation,
                        sequence: child.sequence,
                        parent: child.parent_id.as_deref().map(parse).transpose()?,
                        cwd: AbsolutePath::from_canonical(child.child_cwd)
                            .map_err(|_| Error::InvalidRequest)?,
                        activity: SessionActivity {
                            phase,
                            has_questions: false,
                        },
                        metadata: SessionMetadata {
                            name: child_label(child.name, 512),
                            status: Some(status.to_owned()),
                            started_at_ms: child.started_at_ms.filter(|time| *time > 0),
                            model: child_label(child.model, 256),
                            effort: child_label(child.effort, 64),
                        },
                    },
                )
                .await?;
            routes.core.record_subagent(root, proof).await?;
            return reply(&());
        }
        Hook::Turn(turn) => {
            let (lead, _) = routes.verified_context(turn.context).await?;
            routes.proof.require(headers, lead.session_key()).await?;
            let result = TurnResult {
                turn: parse(&turn.turn_id)?,
                generation: turn.generation,
                normal: turn.normal,
            };
            let write = plugin_sessions::turn_ended(lead.session_key());
            routes.core.record_turn(lead, result, write).await?;
            return reply(&());
        }
    };
    let (lead, session) = routes.verified_context(command.context).await?;
    routes.proof.require(headers, lead.session_key()).await?;
    let offer = command.offer.checked()?;
    let replay = match &command.outcome {
        Outcome::Unreported => return reply(&()),
        Outcome::Deferred => LeaseAck::Deferred,
        Outcome::Dropped => LeaseAck::Dropped,
        Outcome::Started {
            origin,
            entry_id,
            turn_id,
        } if origin == "reviewq" => LeaseAck::Started(ObservedInput {
            entry_id: parse(entry_id)?,
            turn_id: parse(turn_id)?,
        }),
        Outcome::Started { .. } => return Err(Error::Forbidden),
    };
    if routes
        .core
        .replay_lease(lead.clone(), offer.clone(), replay)
        .await?
    {
        return reply(&());
    }
    let result = match command.outcome {
        Outcome::Unreported => return reply(&()),
        Outcome::Deferred => LeaseOutcome::Deferred,
        Outcome::Dropped => LeaseOutcome::Dropped,
        Outcome::Started {
            origin,
            entry_id,
            turn_id,
        } => {
            if origin != "reviewq" {
                return Err(Error::Forbidden);
            }
            LeaseOutcome::Started(ObservedInput {
                entry_id: parse(&entry_id)?,
                turn_id: parse(&turn_id)?,
            })
        }
    };
    routes.core.finish(lead, session, offer, result).await?;
    reply(&())
}

/// `stopping`: the gate's reply for the session's lead, or a release when the session leads
/// no review. The hook names no turn, so the gate counts its blocks per stop sequence.
async fn gate_hook(
    routes: &ClaudeRoutes<'_>,
    context: &ClaudeCommand,
    stop_hook_active: bool,
) -> Result<Box<RawValue>> {
    let gate = match reviewing_session(routes, context).await? {
        Some(session) => {
            routes
                .core
                .stop_check(session, None, stop_hook_active)
                .await?
        }
        None => StopCheckReply::allow(),
    };
    reply(&gate)
}

/// `compacted`: the read-back for the session's lead, or an empty text when the session
/// leads no review.
async fn read_back_hook(
    routes: &ClaudeRoutes<'_>,
    context: &ClaudeCommand,
) -> Result<Box<RawValue>> {
    let text = read_back(&routes.core, reviewing_session(routes, context).await?).await?;
    reply(&text)
}

/// The linked session a gate or read-back hook names, from the store alone: neither reads the
/// transcript. `None` when the session leads no review.
async fn reviewing_session(
    routes: &ClaudeRoutes<'_>,
    context: &ClaudeCommand,
) -> Result<Option<HookSession>> {
    match routes.registered_lead(context).await {
        Ok((lead, ..)) => Ok(Some(HookSession::Linked(lead.session_key().clone()))),
        Err(Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A subagent's label from the plugin: at most `max` bytes, not blank and without control
/// characters, or none.
fn child_label(value: Option<String>, max: usize) -> Option<String> {
    let value = value?;
    (value.len() <= max && !value.trim().is_empty() && !value.chars().any(char::is_control))
        .then_some(value)
}

#[cfg(test)]
mod tests;
