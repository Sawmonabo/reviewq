//! The cursors a transcript read hands out. Each is sealed with its own tag through
//! `Core::encode_cursor` under the key the database keeps, so only this installation opens it.

use std::str::FromStr;

use reviewq_protocol::ids::{RunId, SessionKey, TranscriptCursor};
use serde::{Deserialize, Serialize};

use super::content::{ContentReference, FileContentRef, LiveContentRef};
use super::page::TurnWindow;
use super::search::{LiveSearchItem, Target};
use super::source::{self, FilePosition, Position};
use crate::{Core, Error};

pub(super) const PAGE_CURSOR: &[u8] = b"reviewq-transcript-page-v1";
pub(super) const OVERVIEW_CURSOR: &[u8] = b"reviewq-transcript-prompt-window-v1";
pub(super) const PREVIEWS_CURSOR: &[u8] = b"reviewq-transcript-prompt-page-v1";
pub(super) const AROUND_CURSOR: &[u8] = b"reviewq-transcript-prompt-anchor-v1";
pub(super) const CONTENT_CURSOR: &[u8] = b"reviewq-history-content-v1";
pub(super) const PARTS_CURSOR: &[u8] = b"reviewq-transcript-part-window-v1";
pub(super) const SEARCH_PAGE_CURSOR: &[u8] = b"reviewq-history-search-page-v3";
pub(super) const SEARCH_HIT_CURSOR: &[u8] = b"reviewq-history-search-hit-v3";
pub(super) const DEFAULT_PAGE_LIMIT: u16 = 30;
pub(super) const DEFAULT_JUMP_LIMIT: u16 = 10;
/// The byte budget of a browser page read that names no item limit.
pub const DEFAULT_PAGE_BYTES: usize = 64 * 1024;
/// The largest navigation reply.
pub(super) const MAX_ENVELOPE: usize = 64 * 1024;
/// The item limit and byte budget a live transcript position is sealed with when a prompt
/// bookmark or a search point holds it.
pub(super) const LIVE_PAGE_BUDGET: (u16, usize) = (32, 64 * 1024);

/// Where the next or previous page of a transcript starts.
#[derive(Deserialize, Serialize)]
pub(super) struct Cursor {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) limit: u16,
    live_cursor: Option<String>,
    pub(super) ascending: bool,
    skip_turn: Option<String>,
    pub(super) within: Option<Within>,
    file: Option<Point>,
    pub(super) byte_limit: usize,
}

impl Cursor {
    pub(super) fn new(
        run: &RunId,
        session: &SessionKey,
        generation: &str,
        budget: (u16, usize),
        position: Position,
    ) -> Self {
        Self {
            run: run.to_string(),
            session: session.to_string(),
            generation: generation.into(),
            limit: budget.0,
            byte_limit: budget.1,
            live_cursor: position.cursor,
            file: position.file.map(Into::into),
            ascending: position.ascending,
            skip_turn: position.skip_turn.map(|id| id.to_string()),
            within: position.within.map(|item| Within {
                turn: item.turn.to_string(),
                forward: item.forward,
                item_cursor: item.item_cursor,
                item_anchor: item.item_anchor.map(|id| id.to_string()),
            }),
        }
    }

    pub(super) fn position(&self) -> Result<Position, Error> {
        let parse = |raw: &str| raw.parse().map_err(|_| Error::CursorExpired);
        Ok(Position {
            cursor: self.live_cursor.clone(),
            ascending: self.ascending,
            file: self.file.clone().map(Into::into),
            skip_turn: self.skip_turn.as_deref().map(parse).transpose()?,
            within: self
                .within
                .as_ref()
                .map(|w| {
                    Ok::<_, Error>(TurnWindow {
                        turn: parse(&w.turn)?,
                        forward: w.forward,
                        item_cursor: w.item_cursor.clone(),
                        item_anchor: w
                            .item_anchor
                            .as_deref()
                            .map(|id| id.parse().map_err(|_| Error::CursorExpired))
                            .transpose()?,
                    })
                })
                .transpose()?,
        })
    }
}

/// A checked record boundary of the agent's file, as a cursor holds it.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Point {
    pub(super) offset: u64,
    pub(super) high_water: u64,
    witness: [u8; 32],
}

impl From<FilePosition> for Point {
    fn from(point: FilePosition) -> Self {
        Self {
            offset: point.offset,
            high_water: point.high_water,
            witness: point.witness,
        }
    }
}

impl From<Point> for FilePosition {
    fn from(point: Point) -> Self {
        Self {
            offset: point.offset,
            high_water: point.high_water,
            witness: point.witness,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Within {
    turn: String,
    pub(super) forward: bool,
    item_cursor: Option<String>,
    item_anchor: Option<String>,
}

/// The full text of one item or part, and how far a continued read has come.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Locator {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) item: String,
    pub(super) part: Option<u16>,
    pub(super) position: ContentPosition,
    pub(super) offset: u64,
}

impl Locator {
    pub(super) fn decode(
        core: &Core,
        token: &str,
        run: &RunId,
        session: &SessionKey,
    ) -> Result<Self, Error> {
        let reference: Self = core.decode_cursor(CONTENT_CURSOR, token)?;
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
            ContentPosition::File { point } => ContentReference::File(FileContentRef {
                generation,
                entry,
                part,
                position: point.clone().into(),
            }),
            ContentPosition::Live { turn, hash } => ContentReference::Live(LiveContentRef {
                generation,
                entry,
                part,
                turn: parse(turn)?,
                hash: parse(hash)?,
            }),
        })
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum ContentPosition {
    File { point: Point },
    Live { turn: String, hash: String },
}

/// The prompt groups after one window of the overview.
#[derive(Serialize, Deserialize)]
pub(super) struct OverviewCursor {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) groups: u16,
    pub(super) next_ordinal: u64,
    pub(super) point: Bookmark,
}

/// The prompt previews of one group, from `wanted`.
#[derive(Serialize, Deserialize)]
pub(super) struct PromptCursor {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) next_ordinal: u64,
    pub(super) wanted: u64,
    pub(super) point: Bookmark,
}

/// One item of the transcript, for a page read around it.
#[derive(Serialize, Deserialize)]
pub(super) struct ItemLocator {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) entry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) exact_turn: Option<String>,
    pub(super) point: Bookmark,
}

/// A prompt's place, in the agent's file or in its live transcript.
#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub(super) enum Bookmark {
    File { point: Point },
    Live { position: Box<Cursor> },
}

impl Bookmark {
    pub(super) fn from_bookmark(
        bookmark: &source::Bookmark,
        run: &RunId,
        session: &SessionKey,
        generation: &str,
    ) -> Self {
        match bookmark {
            source::Bookmark::File(point) => Self::File {
                point: point.clone().into(),
            },
            source::Bookmark::Live(position) => Self::Live {
                position: Box::new(Cursor::new(
                    run,
                    session,
                    generation,
                    LIVE_PAGE_BUDGET,
                    position.clone(),
                )),
            },
        }
    }

    pub(super) fn open(self) -> Result<source::Bookmark, Error> {
        Ok(match self {
            Self::File { point } => source::Bookmark::File(point.into()),
            Self::Live { position } => source::Bookmark::Live(position.position()?),
        })
    }
}

/// The parts of one item of the agent's file, from `first`.
#[derive(Deserialize, Serialize)]
pub(super) struct Address {
    pub(super) run: String,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) item: String,
    pub(super) point: Point,
    pub(super) first: u16,
}

/// The next page of one search.
#[derive(Serialize, Deserialize)]
pub(super) struct Continuation {
    pub(super) target: Target,
    pub(super) query: [u8; 32],
    pub(super) reverse: bool,
    pub(super) position: SearchPosition,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub(super) enum SearchPosition {
    File {
        high_water: u64,
        version: [u8; 32],
        record: u64,
        part: u16,
        window: Option<u64>,
        byte: u64,
    },
    Live {
        page: Box<Cursor>,
        tail: Option<String>,
        item: Option<LiveItemAnchor>,
        part: u16,
        window: Option<u64>,
        byte: u64,
    },
}

/// The item of a live transcript page a search continues in.
#[derive(Serialize, Deserialize)]
pub(super) struct LiveItemAnchor {
    pub(super) id: String,
    pub(super) hash: String,
    pub(super) page_size: u16,
}

impl LiveItemAnchor {
    pub(super) fn open(self) -> Result<LiveSearchItem, Error> {
        Ok(LiveSearchItem {
            id: parse(&self.id)?,
            hash: parse(&self.hash)?,
            page_size: self.page_size,
        })
    }
}

/// The cursor of the parts of one item of the agent's file, from `first`.
pub(super) fn parts_cursor(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    reference: &FileContentRef,
    first: u16,
) -> Result<TranscriptCursor, Error> {
    let value = Address {
        run: run.to_string(),
        session: session.to_string(),
        generation: reference.generation.clone(),
        item: reference.entry.to_string(),
        point: reference.position.clone().into(),
        first,
    };
    seal(core, PARTS_CURSOR, &value)
}

/// `value` sealed under `purpose`.
pub(super) fn seal(
    core: &Core,
    purpose: &[u8],
    value: &impl Serialize,
) -> Result<TranscriptCursor, Error> {
    TranscriptCursor::new(&core.encode_cursor(purpose, value)?).map_err(|_| Error::Internal)
}

/// Text a request or a cursor holds, parsed into the type it names.
pub(super) fn parse<T: FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}
