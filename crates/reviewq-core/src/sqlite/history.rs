use std::collections::BTreeMap;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::{InputId, RunId, SessionKey, TurnId};
use rusqlite::{Connection, params};

use crate::Core;
use crate::Error;
use crate::access::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::history::{
    HistoryParent, HistorySession, HistoryStore, PromptOverviewCheckpoint, SourceAnchor,
};
use crate::hosts::identity::{NativeBinding, NativeIdentity, SessionTarget};
use crate::sqlite::queue::{identity_for_review, parse, path, provider, text};
use crate::sqlite::workspace::{allow_review, scope};

mod index;

impl HistoryStore for Core {
    fn prompt_overview_checkpoint(
        &self,
        source: HistorySession,
        start_offset: u64,
    ) -> BoxFuture<'_, Result<Option<PromptOverviewCheckpoint>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| index::read(db, &source, start_offset))
                .await
        })
    }

    fn remember_prompt_overview(
        &self,
        source: HistorySession,
        expected: Option<SourceAnchor>,
        checkpoint: PromptOverviewCheckpoint,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| index::remember(tx, &source, expected, checkpoint))
                .await
        })
    }

    fn verified_history_turns(
        &self,
        actor: Actor,
        source: HistorySession,
        entries: Vec<InputId>,
    ) -> BoxFuture<'_, Result<BTreeMap<InputId, TurnId>, Error>> {
        Box::pin(async move {
            if entries.len() > 100 {
                return Err(Error::InvalidRequest);
            }
            self.store().read(move |db| {
                let run=source.target.run_id().clone();
                let session=source.target.session_key().clone();
                if history_session(db,&actor,run.clone(),session.clone())?!=source {
                    return Err(Error::CursorExpired);
                }
                let ids=serde_json::to_string(&entries.iter().map(|value|value.as_str()).collect::<Vec<_>>())
                    .map_err(|_|Error::Internal)?;
                let mut result=BTreeMap::new();
                let mut select=db.prepare_cached(
                    "SELECT m.native_input_id,m.native_turn_id FROM json_each(?3) j JOIN messages m ON m.native_input_id=j.value
                     WHERE m.run_id=?1 AND m.session_key=?2 AND m.state='started' AND m.actor_key IS NOT NULL",
                )?;
                let mut rows=select.query(params![run.as_str(),session.as_str(),ids])?;
                while let Some(row)=rows.next()? {
                    let entry=parse(text(row,0)?)?;
                    let turn=parse(text(row,1)?)?;
                    if result.insert(entry,turn).is_some() {
                        return Err(Error::Conflict);
                    }
                }
                Ok(result)
            }).await
        })
    }

    fn history_session(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<HistorySession>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |connection| {
                    let source = history_session(connection, &actor, run, session)?;
                    snapshot(connection, source)
                })
                .await
        })
    }
}

pub(crate) fn history_session(
    connection: &Connection,
    actor: &Actor,
    run: RunId,
    session: SessionKey,
) -> Result<HistorySession, Error> {
    let access = scope(connection, actor)?;
    let mut query = connection.prepare_cached(
        "SELECT r.review_id,s.provider,s.profile,s.native_id,s.cwd,s.source_path,
                p.session_key,p.native_id,p.source_path,
                (SELECT root.native_id FROM sessions root WHERE root.session_key=r.lead_session_key AND root.run_id=r.run_id)
         FROM sessions s JOIN runs r ON r.run_id=s.run_id
         LEFT JOIN sessions p ON p.session_key=s.parent_session_key AND p.run_id=r.run_id
         WHERE s.run_id=?1 AND s.session_key=?2 AND
         (s.parent_session_key IS NULL OR p.provider=s.provider AND p.profile=s.profile)",
    )?;
    let mut rows = query.query(params![run.as_str(), session.as_str()])?;
    let row = rows.next()?.ok_or(Error::NotFound)?;
    let review = parse(text(row, 0)?)?;
    let source = identity_for_review(connection, &review)?;
    allow_review(connection, access, &review, &source)?;
    let identity = NativeIdentity::new(
        provider(text(row, 1)?)?,
        path(row.get(2)?)?,
        parse(text(row, 3)?)?,
    );
    if matches!(actor.scope(), ActorScope::NativeSession(owner) if *owner != identity) {
        return Err(Error::NotFound);
    }
    let parent = match row.get::<_, Option<String>>(6)? {
        None => None,
        Some(key) => Some(HistoryParent {
            session_key: parse(&key)?,
            native_id: parse(text(row, 7)?)?,
            root_native_id: if identity.provider() == crate::hosts::identity::HostProvider::Claude {
                row.get::<_, Option<String>>(9)?
                    .as_deref()
                    .map(parse)
                    .transpose()?
            } else {
                None
            },
            source: row.get::<_, Option<Vec<u8>>>(8)?.map(path).transpose()?,
        }),
    };
    Ok(HistorySession {
        target: SessionTarget::new(review, run, session),
        binding: NativeBinding::new(identity, path(row.get(4)?)?),
        source: row.get::<_, Option<Vec<u8>>>(5)?.map(path).transpose()?,
        parent,
    })
}
