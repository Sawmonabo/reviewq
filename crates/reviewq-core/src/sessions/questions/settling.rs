//! The answers the settling task reads: a stored answer whose carrier ended, the connection
//! that wrote it or the live entry that held it, gets one read of the session's record, which
//! settles it `answered` or `closed`. A restart hands over every stored answer still in flight.

use std::os::unix::ffi::OsStrExt;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::{AgentSessionId, ProviderId, ReceiptId, RunId, SessionKey};
use reviewq_utils::fs::AbsolutePath;
use rusqlite::params;
use tokio::time::Instant;

use super::QuestionAccess;
use super::answers::receipt;
use crate::actor::Actor;
use crate::rows::parse;
use crate::settling::{Next, OpenRow};
use crate::transcripts::session;
use crate::{Core, Error};

/// Which stored answers a read settles.
enum AnswerKey {
    /// One answer, by its attempt.
    Attempt(ReceiptId),
    /// The answers to `request` in the conversation `thread` of the agent's home `home`.
    Carried {
        provider: ProviderId,
        home: AbsolutePath,
        thread: AgentSessionId,
        request: String,
    },
}

/// Stored answers whose carrier ended, read once.
struct AnswerRow(AnswerKey);

impl OpenRow for AnswerRow {
    fn read(self: Box<Self>, core: Core) -> BoxFuture<'static, Next> {
        Box::pin(async move {
            match settle(&core, &self.0).await {
                Ok(()) => Next::Settled,
                Err(_) => Next::Again(self),
            }
        })
    }
}

impl Core {
    /// Hands to the settling task, for one read of the session's record, the answers in flight
    /// to `request` in the conversation `thread` of `provider` in `home`, whose carrier ended.
    pub fn settle_answers_later(
        &self,
        provider: ProviderId,
        home: AbsolutePath,
        thread: AgentSessionId,
        request: String,
    ) {
        let key = AnswerKey::Carried {
            provider,
            home,
            thread,
            request,
        };
        self.settle_later(Box::new(AnswerRow(key)), Instant::now());
    }
}

/// Hands every stored answer still in flight to the settling task: a restart ended its carrier.
pub(crate) async fn load_open_answers(core: &Core) {
    let found = core
        .store()
        .read(|db| {
            let mut query = db.prepare_cached(
                "SELECT attempt_id FROM question_attempts WHERE state='submitting'",
            )?;
            let ids = query
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|id| parse(&id?))
                .collect::<Result<Vec<ReceiptId>, Error>>()?;
            Ok::<_, Error>(ids)
        })
        .await;
    for id in found.unwrap_or_default() {
        core.settle_later(Box::new(AnswerRow(AnswerKey::Attempt(id))), Instant::now());
    }
}

/// Reads the answers `key` names once each and records what the session's record shows.
async fn settle(core: &Core, key: &AnswerKey) -> Result<(), Error> {
    const SELECT: &str = "SELECT a.request_id, a.agent_turn_id, a.agent_item_id,
           a.source_generation, a.source_position, a.blocking, a.answer_digest, a.state,
           a.attempt_id, a.session_key, s.run_id, a.actor_key
         FROM question_attempts a JOIN sessions s USING(session_key)";
    let (id, carried) = match key {
        AnswerKey::Attempt(id) => (Some(id.as_str().to_owned()), None),
        AnswerKey::Carried {
            provider,
            home,
            thread,
            request,
        } => (
            None,
            Some((
                provider.as_str().to_owned(),
                home.as_path().as_os_str().as_bytes().to_vec(),
                thread.as_str().to_owned(),
                request.clone(),
            )),
        ),
    };
    let found = core
        .store()
        .read(move |db| {
            let mut rows = Vec::new();
            let mut collect = |row: &rusqlite::Row<'_>| -> Result<(), Error> {
                let session: SessionKey = parse(&row.get::<_, String>(9)?)?;
                let run: RunId = parse(&row.get::<_, String>(10)?)?;
                let key: Vec<u8> = row.get(11)?;
                let actor = [Actor::local_operator(), Actor::agent()]
                    .into_iter()
                    .find(|actor| actor.key() == key.as_slice());
                if let Some(actor) = actor {
                    let stored = receipt(row)?;
                    rows.push((
                        actor.clone(),
                        session::load(db, &actor, run, session)?,
                        stored,
                    ));
                }
                Ok(())
            };
            if let Some(id) = id {
                let mut query = db.prepare_cached(&format!(
                    "{SELECT} WHERE a.attempt_id=?1 AND a.state='submitting'"
                ))?;
                let mut found = query.query([id])?;
                while let Some(row) = found.next()? {
                    collect(row)?;
                }
            }
            if let Some((provider, home, thread, request)) = carried {
                let mut query = db.prepare_cached(&format!(
                    "{SELECT} WHERE s.provider=?1 AND s.agent_home=?2 AND s.agent_id=?3
                       AND a.request_id=?4 AND a.state='submitting'"
                ))?;
                let mut found = query.query(params![provider, home, thread, request])?;
                while let Some(row) = found.next()? {
                    collect(row)?;
                }
            }
            Ok::<_, Error>(rows)
        })
        .await?;
    for (actor, session, stored) in found {
        let agent = core
            .providers()?
            .agents()
            .get(session.binding.identity().provider())?;
        let access = QuestionAccess::new(actor, session, core.clone());
        // A read that panics is read again at the row's pace.
        let read = AssertUnwindSafe(
            agent
                .provider
                .questions()
                .settle_answer(access.clone(), stored.clone()),
        )
        .catch_unwind()
        .await
        .map_err(|_| Error::Unavailable)?;
        let state = match read {
            QuestionState::Answered => QuestionState::Answered,
            _ => QuestionState::Closed,
        };
        access.settle(&stored, state).await?;
    }
    Ok(())
}
