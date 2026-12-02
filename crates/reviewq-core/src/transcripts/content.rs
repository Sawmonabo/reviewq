//! The full text of one item or part, continued by offset.

use reviewq_protocol::api::transcripts::{
    TranscriptAvailability, TranscriptContent, TranscriptContentResponse, TranscriptText,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{
    InputId, ReportHash, RunId, SessionKey, TranscriptCursor, TranscriptGeneration,
    TranscriptItemId, TurnId,
};
use reviewq_protocol::reply::Success;

use super::cursors::{self, CONTENT_CURSOR, ContentPosition, Locator};
use super::source::{FilePosition, Position};
use super::{State, Transcripts, page};
use crate::actor::Actor;
use crate::{Core, Error};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FileContentRef {
    pub generation: String,
    pub entry: InputId,
    pub part: Option<u16>,
    pub position: FilePosition,
}

#[derive(Clone, Debug)]
pub enum ContentReference {
    File(FileContentRef),
    Live(LiveContentRef),
}

impl ContentReference {
    pub fn file(&self) -> Option<&FileContentRef> {
        match self {
            Self::File(reference) => Some(reference),
            Self::Live(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LiveContentRef {
    pub generation: String,
    pub turn: TurnId,
    pub entry: InputId,
    pub part: Option<u16>,
    pub hash: ReportHash,
}

#[derive(Clone, Debug)]
pub struct Content {
    pub generation: String,
    pub text: String,
    pub next_offset: Option<u64>,
}

/// A content read: the sealed reference a page gave and, for a continued read, the cursor of
/// the read before.
pub struct ContentRequest {
    pub reference: String,
    pub cursor: Option<String>,
}

impl Transcripts<'_> {
    /// At most `limit` bytes of the full text a sealed reference names.
    pub async fn content(
        &self,
        state: &State,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        input: ContentRequest,
        limit: u32,
    ) -> Result<TranscriptContentResponse, Error> {
        let core = self.core;
        let reference = Locator::decode(core, &input.reference, &run, &session)?;
        let offset = if let Some(cursor) = input.cursor {
            let mut next: Locator = core.decode_cursor(CONTENT_CURSOR, &cursor)?;
            let offset = next.offset;
            next.offset = 0;
            if next != reference {
                return Err(Error::CursorExpired);
            }
            offset
        } else {
            0
        };
        let source = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let result = match reference.source()? {
            ContentReference::File(verified) => {
                state
                    .files
                    .content(source.value.clone(), verified, offset, limit)
                    .await
            }
            ContentReference::Live(verified) => {
                state
                    .live
                    .as_ref()
                    .ok_or(Error::Unavailable)?
                    .content(source.value.clone(), verified, offset, limit)
                    .await
            }
        };
        let (generation, text, next, reset) = match result {
            Ok(result) => (result.generation, result.text, result.next_offset, false),
            Err(Error::CursorExpired) => {
                let current =
                    page::page_at(state, source.value.clone(), Position::default(), 1).await?;
                (current.generation, String::new(), None, true)
            }
            Err(error) => return Err(error),
        };
        if self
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
                cursors::seal(core, CONTENT_CURSOR, &continuation)
            })
            .transpose()?;
        Ok(Success {
            data: TranscriptContent {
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
            cursor: source.cursor,
        })
    }
}

/// The sealed reference to the full text of `source`, read from its start.
pub fn reference(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    source: &ContentReference,
) -> Result<TranscriptCursor, Error> {
    ranged_reference(core, run, session, source, 0)
}

/// The sealed reference to the full text of `source`, read from `offset`.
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
            ContentPosition::File {
                point: source.position.clone().into(),
            },
        ),
        ContentReference::Live(source) => (
            &source.generation,
            &source.entry,
            source.part,
            ContentPosition::Live {
                turn: source.turn.to_string(),
                hash: source.hash.to_string(),
            },
        ),
    };
    cursors::seal(
        core,
        CONTENT_CURSOR,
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
