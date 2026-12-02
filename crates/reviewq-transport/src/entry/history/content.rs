use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Core;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::transcripts::{self, ContentReference, FileContentRef, LiveContentRef};
use reviewq_protocol::api::transcripts::{
    TranscriptAvailability, TranscriptContent, TranscriptContentResponse, TranscriptText,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{
    RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId,
};
use serde::{Deserialize, Serialize};

use super::{Entry, Point};
use crate::entry::diagrams::{self, Owner};
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};

const TOKEN: &[u8] = b"reviewq-history-content-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::entry) struct ContentQuery {
    #[serde(rename = "ref")]
    pub(in crate::entry) reference: String,
    pub(in crate::entry) cursor: Option<String>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Locator {
    run: String,
    session: String,
    pub(super) generation: String,
    pub(super) item: String,
    part: Option<u16>,
    position: Position,
    offset: u64,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Position {
    File { point: Point },
    Rpc { turn: String, hash: String },
}

impl Locator {
    pub(super) fn decode(
        core: &Core,
        token: &str,
        run: &RunId,
        session: &SessionKey,
    ) -> Result<Self, Error> {
        let reference: Self = core.decode_cursor(TOKEN, token)?;
        if reference.run != run.as_str()
            || reference.session != session.as_str()
            || reference.offset != 0
        {
            return Err(Error::CursorExpired);
        }
        Ok(reference)
    }

    pub(super) fn source(&self) -> Result<ContentReference, Error> {
        let entry = parse(&self.item)?;
        let generation = self.generation.clone();
        let part = self.part;
        Ok(match &self.position {
            Position::File { point } => ContentReference::File(FileContentRef {
                generation,
                entry,
                part,
                position: point.clone().into(),
            }),
            Position::Rpc { turn, hash } => ContentReference::Live(LiveContentRef {
                generation,
                entry,
                part,
                turn: parse(turn)?,
                hash: parse(hash)?,
            }),
        })
    }
}

pub(in crate::entry) async fn content(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<ContentQuery>,
) -> Result<Json<TranscriptContentResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let source = input.reference.clone();
    let mut result = read_content(
        &entry,
        actor.clone(),
        parse(&run)?,
        parse(&session)?,
        input,
        64 * 1024,
    )
    .await?;
    if result.data.complete && result.data.offset.get() == 0 && !result.data.reset {
        result.data.display = diagrams::observe(
            &entry,
            &actor,
            Owner::Native {
                run,
                session,
                source,
                window: None,
            },
            result.data.text.as_str(),
            diagrams::client_font(&headers).as_ref(),
        );
    }
    Ok(Json(result))
}

pub(in crate::entry) async fn read_content(
    entry: &Entry,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    input: ContentQuery,
    limit: u32,
) -> Result<TranscriptContentResponse, Error> {
    let core = &entry.core;
    let reference = Locator::decode(core, &input.reference, &run, &session)?;
    let offset = if let Some(cursor) = input.cursor {
        let mut next: Locator = core.decode_cursor(TOKEN, &cursor)?;
        let offset = next.offset;
        next.offset = 0;
        if next != reference {
            return Err(Error::CursorExpired);
        }
        offset
    } else {
        0
    };
    let source = entry
        .core
        .transcripts()
        .session(actor.clone(), run.clone(), session.clone())
        .await?;
    let result = match reference.source()? {
        ContentReference::File(verified) => {
            entry
                .file_transcripts
                .content(source.value.clone(), verified, offset, limit)
                .await
        }
        ContentReference::Live(verified) => {
            entry
                .host
                .as_ref()
                .ok_or(Error::Unavailable)?
                .content(source.value.clone(), verified, offset, limit)
                .await
        }
    };
    let (generation, text, next, reset) = match result {
        Ok(result) => (result.generation, result.text, result.next_offset, false),
        Err(Error::CursorExpired) => {
            let current = super::native_page(
                entry,
                source.value.clone(),
                transcripts::Position::default(),
                1,
            )
            .await?;
            (current.generation, String::new(), None, true)
        }
        Err(error) => return Err(error),
    };
    if entry
        .core
        .transcripts()
        .session(actor, run.clone(), session.clone())
        .await?
        .value
        != source.value
    {
        return Err(Error::CursorExpired);
    }
    let next_cursor = next
        .map(|offset| {
            let mut continuation = reference.clone();
            continuation.offset = offset;
            encode(core, &continuation)
        })
        .transpose()?;
    success(
        TranscriptContent {
            run_id: run.clone(),
            session_key: session.clone(),
            entry_id: TranscriptItemId::new(&reference.item).map_err(|_| Error::Internal)?,
            generation: TranscriptGeneration::new(&generation).map_err(|_| Error::Internal)?,
            availability: TranscriptAvailability::Available,
            offset: SafeCount::new(offset).ok_or(Error::Internal)?,
            text: TranscriptText::new(text).ok_or(Error::Internal)?,
            complete: next_cursor.is_none() && !reset,
            next_cursor,
            reset,
            display: None,
        },
        source.cursor,
    )
}

pub(super) fn reference(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    source: &ContentReference,
) -> Result<TranscriptCursor, Error> {
    ranged_reference(core, run, session, source, 0)
}

pub(super) fn ranged_reference(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    source: &ContentReference,
    offset: u64,
) -> Result<TranscriptCursor, Error> {
    let (generation, item, part, position) = match source {
        ContentReference::File(source) => (
            &source.generation,
            &source.entry,
            source.part,
            Position::File {
                point: source.position.clone().into(),
            },
        ),
        ContentReference::Live(source) => (
            &source.generation,
            &source.entry,
            source.part,
            Position::Rpc {
                turn: source.turn.to_string(),
                hash: source.hash.to_string(),
            },
        ),
    };
    encode(
        core,
        &Locator {
            run: run.to_string(),
            session: session.to_string(),
            generation: generation.clone(),
            item: item.to_string(),
            part,
            position,
            offset,
        },
    )
}

fn encode(core: &Core, locator: &Locator) -> Result<TranscriptCursor, Error> {
    TranscriptCursor::new(&core.encode_cursor(TOKEN, locator)?).map_err(|_| Error::Internal)
}
