//! The questions a session asks: each held open until it is answered in ReviewQ, or how it
//! ended in the session.

use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::providers::agents::services::QuestionCallbacks;
use reviewq_core::sessions::{HeldQuestion, QuestionAccess};
use reviewq_core::{Error, Result};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::ReportHash;
use serde::Deserialize;
use serde_json::value::RawValue;

use super::{ClaudeCommand, ClaudeRoutes, parse};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Address {
    generation: String,
    turn_id: String,
    assistant_id: String,
    call_id: String,
}

impl Address {
    fn checked(self) -> Result<HeldQuestion> {
        if self.generation.len() != 32
            || !self
                .generation
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::InvalidRequest);
        }
        Ok(HeldQuestion {
            generation: self.generation,
            turn: parse(&self.turn_id)?,
            assistant: parse(&self.assistant_id)?,
            call: parse(&self.call_id)?,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Watch {
    context: ClaudeCommand,
    address: Address,
    input: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Finish {
    context: ClaudeCommand,
    address: Address,
    status: Outcome,
    answer_digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Answered,
    Closed,
    Unavailable,
}

/// Holds the question the body names open until it is answered in ReviewQ, then answers with
/// the answers; `null` when the service stops first.
pub(super) async fn watch(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Watch = request.decode()?;
    if !routes.core.sends_allowed() {
        return Err(Error::Unavailable);
    }
    let address = command.address.checked()?;
    let (lead, session) = routes.verified_context(command.context).await?;
    routes
        .proof
        .require(&request.headers, lead.session_key())
        .await?;
    let claude = routes.present()?;
    routes
        .core
        .fence(lead.clone(), address.clone(), false)
        .await?;
    let input = serde_json::to_vec(&command.input).map_err(|_| Error::InvalidRequest)?;
    let access = QuestionAccess::new(
        Actor::agent_session(session.binding.identity().clone()),
        session.clone(),
        routes.core.clone(),
    );
    let receiver = claude
        .watch_question(&access, address.clone(), &input)
        .await?;
    if let Err(error) = routes.core.fence(lead.clone(), address.clone(), true).await {
        claude.settle_question(&session, &address, QuestionState::Unavailable, None);
        return Err(error);
    }
    let mut shutdown = routes.shutdown.clone();
    let result = tokio::select! {
        result = receiver => result.ok(),
        _ = shutdown.wait_for(|shutdown| *shutdown) => None,
    };
    if result.is_some() {
        if let Err(error) = routes
            .core
            .fence(lead.clone(), address.clone(), false)
            .await
        {
            if claude.settle_question(&session, &address, QuestionState::Unavailable, None) {
                let _ = routes.core.fence(lead, address, true).await;
            }
            return Err(error);
        }
    } else if claude.settle_question(&session, &address, QuestionState::Unavailable, None) {
        let _ = routes.core.fence(lead, address, true).await;
    }
    reply(&result)
}

/// How the question the body names ended in the session: answered there, closed or no longer
/// answerable.
pub(super) async fn finish(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Finish = request.decode()?;
    let address = command.address.checked()?;
    let (lead, session) = routes.verified_context(command.context).await?;
    routes
        .proof
        .require(&request.headers, lead.session_key())
        .await?;
    let claude = routes.present()?;
    routes
        .core
        .fence(lead.clone(), address.clone(), false)
        .await?;
    let status = match command.status {
        Outcome::Answered => QuestionState::Answered,
        Outcome::Closed => QuestionState::Closed,
        Outcome::Unavailable => QuestionState::Unavailable,
    };
    let answer_digest: Option<ReportHash> =
        command.answer_digest.as_deref().map(parse).transpose()?;
    if claude.settle_question(&session, &address, status, answer_digest) {
        routes.core.fence(lead, address, true).await?;
    }
    reply(&())
}
