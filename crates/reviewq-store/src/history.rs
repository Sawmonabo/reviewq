use std::collections::BTreeMap;

use reviewq_app::access::{Actor, ActorScope, AppError, AppFuture};
use reviewq_app::events::Snapshot;
use reviewq_app::history::search::index::{self as search, CandidateIndex, CandidateWriter};
use reviewq_app::history::{
    HistoryParent, HistorySession, HistoryStore, PromptOverviewCheckpoint, SourceAnchor,
};
use reviewq_app::hosts::identity::{NativeBinding, NativeIdentity, SessionTarget};
use reviewq_protocol::ids::{InputId, RunId, SessionKey, TurnId};
use rusqlite::{Connection, params};

use crate::events::snapshot;
use crate::queue::{identity_for_review, parse, path, provider, text};
use crate::workspace::{allow_review, scope};
use crate::{IndexProof, IndexReader, IndexWriter, SqliteStore};

mod index;

impl HistoryStore for SqliteStore {
    fn prompt_overview_checkpoint(
        &self,
        source: HistorySession,
        start_offset: u64,
    ) -> AppFuture<'_, Option<PromptOverviewCheckpoint>> {
        Box::pin(async move {
            self.read(move |db| index::read(db, &source, start_offset))
                .await
        })
    }

    fn remember_prompt_overview(
        &self,
        source: HistorySession,
        expected: Option<SourceAnchor>,
        checkpoint: PromptOverviewCheckpoint,
    ) -> AppFuture<'_, ()> {
        Box::pin(async move {
            self.write(move |tx| index::remember(tx, &source, expected, checkpoint))
                .await
        })
    }

    fn verified_history_turns(
        &self,
        actor: Actor,
        source: HistorySession,
        entries: Vec<InputId>,
    ) -> AppFuture<'_, BTreeMap<InputId, TurnId>> {
        Box::pin(async move {
            if entries.len() > 100 {
                return Err(AppError::InvalidRequest);
            }
            self.read(move |db| {
                let run=source.target.run_id().clone();
                let session=source.target.session_key().clone();
                if history_session(db,&actor,run.clone(),session.clone())?!=source {
                    return Err(AppError::CursorExpired);
                }
                let ids=serde_json::to_string(&entries.iter().map(|value|value.as_str()).collect::<Vec<_>>())
                    .map_err(|_|AppError::Internal)?;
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
                        return Err(AppError::Conflict);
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
    ) -> AppFuture<'_, Snapshot<HistorySession>> {
        Box::pin(async move {
            self.read(move |connection| {
                let source = history_session(connection, &actor, run, session)?;
                snapshot(connection, source)
            })
            .await
        })
    }
}

impl search::SearchIndex for SqliteStore {
    fn reader(&self, key: [u8; 32], trigram: &str) -> Option<Box<dyn CandidateIndex>> {
        let reader = self.search_index().reader(key, trigram)?;
        Some(Box::new(reader))
    }

    fn proof(&self, source: [u8; 32]) -> Option<search::IndexProof> {
        self.search_index()
            .proof(source)
            .map(search::IndexProof::from)
    }

    fn writer(
        &self,
        key: [u8; 32],
        reuse: Option<search::IndexProof>,
    ) -> Result<Box<dyn CandidateWriter>, AppError> {
        let writer = self
            .search_index()
            .writer(key, reuse.map(IndexProof::from))?;
        Ok(Box::new(writer))
    }
}

impl CandidateIndex for IndexReader {
    fn covered_through(&self) -> u64 {
        IndexReader::covered_through(self)
    }

    fn next(&self, record: u64, reverse: bool) -> Result<Option<u64>, AppError> {
        IndexReader::next(self, record, reverse).map_err(AppError::from)
    }
}

impl CandidateWriter for IndexWriter {
    fn covered_through(&self) -> u64 {
        IndexWriter::covered_through(self)
    }

    fn begin_record(&mut self, start: u64) -> Result<(), AppError> {
        IndexWriter::begin_record(self, start).map_err(AppError::from)
    }

    fn folded_chunk(&mut self, folded: &str) -> Result<(), AppError> {
        IndexWriter::folded_chunk(self, folded).map_err(AppError::from)
    }

    fn commit_record(&mut self, end: u64, certified: bool) -> Result<(), AppError> {
        IndexWriter::commit_record(self, end, certified).map_err(AppError::from)
    }

    fn publish(self: Box<Self>, proof: search::IndexProof) -> Result<(), AppError> {
        IndexWriter::publish(*self, proof.into()).map_err(AppError::from)
    }
}

impl From<IndexProof> for search::IndexProof {
    fn from(proof: IndexProof) -> Self {
        Self {
            source: proof.source,
            observation: proof.observation,
            high_water: proof.high_water,
            covered_through: proof.covered_through,
            prefix_hash: proof.prefix_hash,
            capped: proof.capped,
        }
    }
}

impl From<search::IndexProof> for IndexProof {
    fn from(proof: search::IndexProof) -> Self {
        Self {
            source: proof.source,
            observation: proof.observation,
            high_water: proof.high_water,
            covered_through: proof.covered_through,
            prefix_hash: proof.prefix_hash,
            capped: proof.capped,
        }
    }
}

pub(crate) fn history_session(
    connection: &Connection,
    actor: &Actor,
    run: RunId,
    session: SessionKey,
) -> Result<HistorySession, AppError> {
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
    let row = rows.next()?.ok_or(AppError::NotFound)?;
    let review = parse(text(row, 0)?)?;
    let source = identity_for_review(connection, &review)?;
    allow_review(connection, access, &review, &source)?;
    let identity = NativeIdentity::new(
        provider(text(row, 1)?)?,
        path(row.get(2)?)?,
        parse(text(row, 3)?)?,
    );
    if matches!(actor.scope(), ActorScope::NativeSession(owner) if *owner != identity) {
        return Err(AppError::NotFound);
    }
    let parent = match row.get::<_, Option<String>>(6)? {
        None => None,
        Some(key) => Some(HistoryParent {
            session_key: parse(&key)?,
            native_id: parse(text(row, 7)?)?,
            root_native_id: if identity.provider()
                == reviewq_app::hosts::identity::HostProvider::Claude
            {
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
