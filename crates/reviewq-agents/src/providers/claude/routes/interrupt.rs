//! The request a plugin with the stop call holds open for its running turn: answered with the
//! turn once a stop is open for it, held by the same presence generation, on a session whose
//! process ReviewQ can vouch for.

use reviewq_core::providers::agents::routes::{RouteRequest, reply};
use reviewq_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::{ClaudeCommand, ClaudeRoutes, parse};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Held {
    context: ClaudeCommand,
    generation: String,
    turn_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stop<'a> {
    turn_id: &'a str,
}

/// Holds the request the body names open until a stop of its turn is open for its generation
/// and the session's process is vouched for, then answers with the turn. The service's
/// shutdown answers `Unavailable`, which the plugin asks again after.
pub(super) async fn hold(
    routes: &ClaudeRoutes<'_>,
    request: RouteRequest,
) -> Result<Box<RawValue>> {
    let command: Held = request.decode()?;
    let (lead, _) = routes.verified_context(command.context).await?;
    routes
        .proof
        .require(&request.headers, lead.session_key())
        .await?;
    let claude = routes.present()?;
    let turn = parse(&command.turn_id)?;
    let _holding = claude
        .stops
        .hold(lead.session_key().clone(), turn, command.generation.clone());
    let mut written = routes.core.stop_writes();
    let mut shutdown = routes.shutdown.clone();
    loop {
        written.mark_unchanged();
        let open = routes
            .core
            .stop_open(
                lead.clone(),
                parse(&command.turn_id)?,
                command.generation.clone(),
            )
            .await?;
        if open && claude.host_trusted(&lead).await {
            return reply(&Stop {
                turn_id: &command.turn_id,
            });
        }
        tokio::select! {
            changed = written.changed() => changed.map_err(|_| Error::Unavailable)?,
            _ = shutdown.wait_for(|shutdown| *shutdown) => return Err(Error::Unavailable),
        }
    }
}
