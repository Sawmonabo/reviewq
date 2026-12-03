//! Who made a Codex tool call. A Codex tool call names its thread and call in the request's
//! `_meta`, as Codex's `mcp_tool_call.rs` writes them, and its turn and parent thread in the
//! turn metadata object under `x-codex-turn-metadata`. The thread ties the call to a run's lead
//! by thread alone, as the Codex hooks do, on a review of a configured project.

use std::str::FromStr;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{
    ActiveCall, AgentSessions, CallerClaim, CallerLookup, SessionProof,
};
use reviewq_core::reports::runs_called_from;
use reviewq_core::sessions::lead_for_run;
use reviewq_core::sessions::readiness::{Readiness, ReadinessCheck};
use reviewq_core::sessions::{lead_of_registered_session, runs_with_subagent, subagent_recordings};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_protocol::api::sessions::TerminalHandoff;
use reviewq_protocol::ids::{AgentSessionId, ProviderId, ResourceId, RunId, TurnId};
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::descriptor::DESCRIPTOR;

#[cfg(test)]
mod tests;

/// `_meta` key of the calling Codex thread.
const THREAD_ID: &str = "threadId";
/// `_meta` key of Codex's ID for this tool call.
const CALL_ID: &str = "callId";
/// `_meta` key of the turn metadata object.
const TURN_METADATA: &str = "x-codex-turn-metadata";
/// Turn metadata key of the turn the call runs in.
const TURN_ID: &str = "turn_id";
/// Turn metadata key of the thread that spawned a subagent's thread.
const PARENT_THREAD_ID: &str = "parent_thread_id";

/// Codex's threads as its tool calls name them, and the sessions part of a Codex this
/// installation lacks. It holds nothing, so tool calls are read whether or not Codex is set up
/// here, and it proves no thread: Codex itself does. Everything else answers as for a Codex
/// that is not there.
pub(crate) struct CodexSessions;

impl AgentSessions for CodexSessions {
    /// Reads the calling thread from `_meta`, with its parent thread and turn from the turn
    /// metadata when present. `Forbidden` when `_meta` names no thread or no call, because such
    /// a call cannot be attributed, and `InvalidRequest` for a malformed thread or turn ID. A
    /// tool route's binding is Claude Code's, so it is `Forbidden` too.
    fn read_caller(&self, claim: CallerClaim) -> Result<CallerLookup, Error> {
        let CallerClaim::Mcp(meta) = claim else {
            return Err(Error::Forbidden);
        };
        let thread = meta
            .get(THREAD_ID)
            .and_then(Value::as_str)
            .ok_or(Error::Forbidden)?;
        let call_id = meta
            .get(CALL_ID)
            .and_then(Value::as_str)
            .and_then(|id| ResourceId::new(id).ok())
            .ok_or(Error::Forbidden)?;
        let turn_metadata = meta.get(TURN_METADATA).and_then(Value::as_object);
        let thread: AgentSessionId = thread.parse().map_err(|_| Error::InvalidRequest)?;
        let parent: Option<AgentSessionId> = turn_field(turn_metadata, PARENT_THREAD_ID)?;
        Ok(CallerLookup {
            call_id: call_id.as_str().to_owned(),
            turn: turn_field(turn_metadata, TURN_ID)?,
            find: Arc::new(move |db| find(db, &thread, parent.as_ref())),
        })
    }

    /// Codex is not set up here, so no thread can be proven.
    fn prove(&self, _: AgentSessionId) -> BoxFuture<'_, Result<SessionProof, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// Not asked: core holds a lead whose agent is not there before it asks.
    fn readiness<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: ReadinessCheck,
    ) -> BoxFuture<'a, Result<Readiness, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn ended_and_idle<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: &'a TurnId,
    ) -> BoxFuture<'a, Result<bool, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    fn verify_active_call<'a>(
        &'a self,
        _: &'a LeadTarget,
        _: Option<&'a TurnId>,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ActiveCall, Error>> {
        Box::pin(async { Err(Error::Unavailable) })
    }

    /// Codex's program and home folder are to be configured first.
    fn terminal<'a>(
        &'a self,
        _: &'a TranscriptSession,
        _: bool,
    ) -> BoxFuture<'a, Result<TerminalHandoff, Error>> {
        Box::pin(async { Ok(TerminalHandoff::ConfigureProvider) })
    }
}

/// The calling thread's lead, and the thread itself when it is not the lead. The thread is the
/// lead when it is the lead's registered thread. Any other thread is a child, verified as
/// descending from the lead: through `parent` when that is the lead or an already bound child
/// of the run, otherwise through the children ReviewQ discovered. `Forbidden` when no lead is
/// found.
fn find(
    db: &Connection,
    thread: &AgentSessionId,
    parent: Option<&AgentSessionId>,
) -> Result<(LeadTarget, Option<AgentSessionId>), Error> {
    let codex = DESCRIPTOR.provider_id()?;
    if let Some(lead) = lead_of_registered_session(db, &codex, thread)? {
        return Ok((lead, None));
    }
    let mut lead = None;
    if let Some(parent) = parent {
        lead = lead_of_registered_session(db, &codex, parent)?;
        if lead.is_none() {
            lead = bound_child_lead(db, &codex, parent)?;
        }
    }
    if lead.is_none() {
        lead = discovered_lead(db, &codex, thread)?;
    }
    let lead = lead.ok_or(Error::Forbidden)?;
    Ok((lead, Some(thread.clone())))
}

/// A string field of the turn metadata, parsed; `None` when the metadata or the field is
/// absent.
fn turn_field<T: FromStr>(
    metadata: Option<&Map<String, Value>>,
    key: &str,
) -> Result<Option<T>, Error> {
    metadata
        .and_then(|metadata| metadata.get(key))
        .and_then(Value::as_str)
        .map(|value| value.parse().map_err(|_| Error::InvalidRequest))
        .transpose()
}

/// The lead of the run `parent` is already bound to as a child: a discovered child session
/// of the run, or a thread whose earlier tool call the run accepted.
fn bound_child_lead(
    db: &Connection,
    codex: &ProviderId,
    parent: &AgentSessionId,
) -> Result<Option<LeadTarget>, Error> {
    let mut runs = runs_with_subagent(db, codex, parent)?;
    for run in runs_called_from(db, codex, parent)? {
        if !runs.contains(&run) {
            runs.push(run);
        }
    }
    run_codex_lead(db, codex, &runs)
}

/// The lead of the run whose discovered children include `thread`. A thread recorded twice,
/// even by one run under two profiles, has no lead.
fn discovered_lead(
    db: &Connection,
    codex: &ProviderId,
    thread: &AgentSessionId,
) -> Result<Option<LeadTarget>, Error> {
    let runs = subagent_recordings(db, codex, thread)?;
    run_codex_lead(db, codex, &runs)
}

/// The one run's lead, when its own Codex thread binds to it as a registered lead.
fn run_codex_lead(
    db: &Connection,
    codex: &ProviderId,
    runs: &[RunId],
) -> Result<Option<LeadTarget>, Error> {
    let [run] = runs else {
        return Ok(None);
    };
    let Some(lead) = lead_for_run(db, run)? else {
        return Ok(None);
    };
    let thread = lead.binding().identity().agent_session_id();
    let bound = lead_of_registered_session(db, codex, thread)?;
    Ok(bound.filter(|bound| bound == &lead))
}
