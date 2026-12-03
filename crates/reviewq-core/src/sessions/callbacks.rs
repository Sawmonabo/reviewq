//! The callbacks an agent's code makes into sessions: the lead of a session, a reported
//! subagent, and the launch a new session belongs to; and the page of tracked sessions an
//! attention poll hands each agent.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{ProviderId, SessionKey};
use rusqlite::Connection;

use crate::actor::Actor;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{AgentProvider, TrackedSession};
use crate::providers::agents::services::SessionCallbacks;
use crate::rows::parse;
use crate::sessions::subagents::record_reported_subagent;
use crate::transcripts::session;
use crate::{Core, Error};

impl SessionCallbacks for Core {
    fn pending_launch(
        &self,
        context: crate::sessions::HookContext,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            // The session may be one a launch started: the agent's list says which.
            self.settle_unlinked_launches(&context).await;
            self.store()
                .read(move |db| crate::launch::pending_launches(db, &context))
                .await
        })
    }

    fn record_subagent(
        &self,
        lead: LeadTarget,
        child: crate::sessions::ProvenSubagent,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_reported_subagent(tx, lead, child))
                .await
        })
    }
}

/// One page of the tracked sessions of `agents`, each an agent with an attention part: the
/// ones after `after` in key order, continuing from the first once the end is reached, so a
/// poll observes a page whenever any session is tracked and no session twice in one page.
/// Each carries what its agent kept of its earlier polls, read in this same read.
pub(crate) fn tracked_sessions(
    db: &Connection,
    agents: &[(ProviderId, Arc<dyn AgentProvider>)],
    after: Option<SessionKey>,
) -> Result<Vec<TrackedSession>, Error> {
    let watched = agents.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>();
    let watched = serde_json::to_string(&watched).map_err(|_| Error::Internal)?;
    let mut statement = db.prepare_cached(
        "SELECT s.run_id,s.session_key,x.started_at_ms,
           s.parent_session_key IS NULL
             AND EXISTS(SELECT 1 FROM report_settle_waiting w WHERE w.run_id=s.run_id)
         FROM sessions s JOIN runs x USING(run_id) JOIN reviews r USING(review_id)
         WHERE s.provider IN (SELECT value FROM json_each(?2)) AND r.state='open'
           AND EXISTS(SELECT 1 FROM settings_projects c WHERE c.origin=r.origin AND c.project_id=r.project_id)
         ORDER BY s.session_key>?1 DESC, s.session_key LIMIT 8",
    )?;
    let rows = statement.query_map(
        [
            after.as_ref().map_or("", |id| id.as_str()),
            watched.as_str(),
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, bool>(3)?,
            ))
        },
    )?;
    let mut output = Vec::new();
    for row in rows {
        let (run, key, started_at_ms, idle_decides) = row?;
        let session = session::load(db, &Actor::local_operator(), parse(&run)?, parse(&key)?)?;
        let questions = crate::sessions::questions::active_async(db, &session)?;
        let provider = session.binding.identity().provider();
        let (known_failure, child_cursor) = match agents
            .iter()
            .find(|(id, _)| id == provider)
            .and_then(|(_, agent)| agent.attention())
        {
            Some(poll) => poll.last_poll(db, session.target.session_key())?,
            None => (None, None),
        };
        output.push(TrackedSession {
            session,
            questions,
            started_at_ms,
            idle_decides,
            known_failure,
            child_cursor,
        });
    }
    Ok(output)
}
