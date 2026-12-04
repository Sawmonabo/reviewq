//! Searching a transcript for a literal: the request, the hits and the pages, for the agent's
//! file and for its live transcript, and locating one hit for the page read.

use reviewq_protocol::api::transcripts::search::{
    TranscriptSearchDestination, TranscriptSearchDestinationResponse, TranscriptSearchDocument,
    TranscriptSearchHit, TranscriptSearchPage,
};
use reviewq_protocol::api::transcripts::{
    TranscriptAvailability, TranscriptSearchDocumentMode, TranscriptText,
};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::{
    InputId, ReportHash, RunId, SessionKey, TranscriptCursor, TranscriptGeneration,
    TranscriptItemId,
};
use reviewq_protocol::reply::Success;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Transcripts;
use super::content::{self, ContentReference, FileContentRef, LiveContentRef};
use super::cursors::{
    self, Continuation, Cursor, LIVE_PAGE_BUDGET, LiveItemAnchor, Point, SEARCH_HIT_CURSOR,
    SEARCH_PAGE_CURSOR, SearchPosition, parse, parts_cursor,
};
use super::navigation::item_reference;
use super::session::TranscriptSession;
use super::source::{Bookmark, Position};
use super::stream::LiveStamp;
use crate::actor::Actor;
use crate::search::Literal;
use crate::{Core, Error};

pub mod document;
pub mod index;
pub mod large;
pub mod matches;
pub mod scan;
pub mod scanned;

pub const MAX_SEARCH_HITS: usize = 16;

pub struct SearchQuery {
    pub literal: Literal,
    pub from: Option<SearchCursor>,
    pub reverse: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceObservation {
    pub high_water: u64,
    pub version: [u8; 32],
}

/// Scan order within a complete record. Part zero represents combined prose.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SearchPoint {
    pub record: u64,
    pub part: u16,
    pub window: Option<u64>,
    pub byte: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchCursor {
    pub observation: SourceObservation,
    pub point: SearchPoint,
}

#[derive(Clone, Debug)]
pub struct DocumentMatch {
    pub hash: ReportHash,
    pub byte_start: u64,
    pub mode: DocumentMatchMode,
    /// Where a hit in a scanned text ends and is written.
    pub scanned: Option<ScannedPlace>,
}

/// A scanned hit's window after the cut it crosses, and its source bytes where its window's
/// text has pieces.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct ScannedPlace {
    pub next_window_start: Option<u64>,
    pub source_start: Option<u64>,
    pub source_end: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentMatchMode {
    Window,
    Canonical,
    TableBody,
    Source,
    /// Matched in the text its windows show, for a text past the reader's limits.
    Scanned,
}

#[derive(Debug)]
pub struct SearchHit<Reference = FileContentRef, Position = SearchPoint> {
    pub reference: Reference,
    pub point: Position,
    pub tool_call: Option<InputId>,
    pub before: String,
    pub matched: String,
    pub after: String,
    pub output_offset: u64,
    pub output_bytes: u64,
    pub start_utf16: u64,
    pub end_utf16: u64,
    pub markdown: bool,
    pub document: Option<DocumentMatch>,
    pub ordinal: u64,
}

pub struct SearchPage {
    pub generation: String,
    pub observation: SourceObservation,
    pub hits: Vec<SearchHit>,
    pub next: Option<SearchPoint>,
    pub partial: bool,
}

pub struct LiveSearchQuery {
    pub literal: Literal,
    pub from: Option<(LiveStamp, LiveSearchPoint)>,
    pub reverse: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSearchPoint {
    pub page: Position,
    pub entry: Option<LiveSearchItem>,
    pub part: u16,
    pub window: Option<u64>,
    pub byte: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSearchItem {
    pub id: InputId,
    pub hash: ReportHash,
    pub page_size: u16,
}

pub struct LiveSearchPage {
    pub observation: LiveStamp,
    pub hits: Vec<SearchHit<LiveContentRef, LiveSearchPoint>>,
    pub next: Option<LiveSearchPoint>,
    pub partial: bool,
}

/// The run and session a search cursor or hit was sealed for.
#[derive(Serialize, Deserialize)]
pub(super) struct Target {
    run: String,
    session: String,
}

impl Target {
    fn new(run: &RunId, session: &SessionKey) -> Self {
        Self {
            run: run.to_string(),
            session: session.to_string(),
        }
    }

    fn require(&self, run: &RunId, session: &SessionKey) -> Result<(), Error> {
        if self.run != run.as_str() || self.session != session.as_str() {
            return Err(Error::CursorExpired);
        }
        Ok(())
    }
}

/// One hit, sealed so the locate read can find it again.
#[derive(Serialize, Deserialize)]
struct Hit {
    target: Target,
    generation: String,
    entry: String,
    part: Option<u16>,
    source: HitSource,
    tool: Option<String>,
    offset: u64,
    #[serde(default)]
    output_bytes: Option<u64>,
    start: u64,
    end: u64,
    markdown: bool,
    document: Option<Document>,
    matched: String,
    ordinal: u64,
}

#[derive(Serialize, Deserialize)]
struct Document {
    sha256: String,
    byte_start: u64,
    mode: TranscriptSearchDocumentMode,
    #[serde(default)]
    scanned: ScannedPlace,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum HitSource {
    File {
        version: [u8; 32],
        point: Point,
    },
    Live {
        turn: String,
        hash: String,
        anchor: Box<Cursor>,
        tail: Option<String>,
    },
}

struct SearchScope<'a> {
    core: &'a Core,
    run: &'a RunId,
    session: &'a SessionKey,
    query: [u8; 32],
    reverse: bool,
}

impl SearchScope<'_> {
    fn cursor(&self, position: SearchPosition, reverse: bool) -> Result<TranscriptCursor, Error> {
        cursors::seal(
            self.core,
            SEARCH_PAGE_CURSOR,
            &Continuation {
                target: Target::new(self.run, self.session),
                query: self.query,
                reverse,
                position,
            },
        )
    }

    fn live_position(&self, point: LiveSearchPoint, stamp: &LiveStamp) -> SearchPosition {
        SearchPosition::Live {
            page: Box::new(self.live_anchor(point.page, &stamp.generation)),
            tail: stamp.tail.clone(),
            item: point.entry.map(|entry| LiveItemAnchor {
                id: entry.id.to_string(),
                hash: entry.hash.to_string(),
                page_size: entry.page_size,
            }),
            part: point.part,
            window: point.window,
            byte: point.byte,
        }
    }

    fn live_anchor(&self, page: Position, generation: &str) -> Cursor {
        Cursor::new(self.run, self.session, generation, LIVE_PAGE_BUDGET, page)
    }

    fn open(&self, input: &str) -> Result<SearchPosition, Error> {
        let saved: Continuation = self.core.decode_cursor(SEARCH_PAGE_CURSOR, input)?;
        saved.target.require(self.run, self.session)?;
        if saved.query != self.query || saved.reverse != self.reverse {
            return Err(Error::CursorExpired);
        }
        Ok(saved.position)
    }

    fn page(
        &self,
        generation: Option<String>,
        availability: TranscriptAvailability,
        hits: Vec<TranscriptSearchHit>,
        next_cursor: Option<TranscriptCursor>,
    ) -> Result<TranscriptSearchPage, Error> {
        Ok(TranscriptSearchPage {
            run_id: self.run.clone(),
            session_key: self.session.clone(),
            generation: generation
                .map(|value| TranscriptGeneration::new(&value).map_err(|_| Error::Internal))
                .transpose()?,
            availability,
            hits,
            next_cursor,
        })
    }

    fn hit<R, P>(
        &self,
        found: SearchHit<R, P>,
        origin: HitIdentity,
        cursors: (TranscriptCursor, TranscriptCursor),
    ) -> Result<TranscriptSearchHit, Error> {
        let signed = Hit {
            target: Target::new(self.run, self.session),
            generation: origin.generation,
            entry: origin.entry,
            part: origin.part,
            source: origin.source,
            tool: found.tool_call.map(|call| call.to_string()),
            offset: found.output_offset,
            output_bytes: Some(found.output_bytes),
            start: found.start_utf16,
            end: found.end_utf16,
            markdown: found.markdown,
            document: found.document.map(|proof| Document {
                sha256: proof.hash.to_string(),
                byte_start: proof.byte_start,
                mode: match proof.mode {
                    DocumentMatchMode::Window => TranscriptSearchDocumentMode::Window,
                    DocumentMatchMode::Canonical => TranscriptSearchDocumentMode::Canonical,
                    DocumentMatchMode::TableBody => TranscriptSearchDocumentMode::TableBody,
                    DocumentMatchMode::Source => TranscriptSearchDocumentMode::Source,
                    DocumentMatchMode::Scanned => TranscriptSearchDocumentMode::Scanned,
                },
                scanned: proof.scanned.unwrap_or_default(),
            }),
            matched: found.matched.clone(),
            ordinal: found.ordinal,
        };
        Ok(TranscriptSearchHit {
            hit: cursors::seal(self.core, SEARCH_HIT_CURSOR, &signed)?,
            entry_id: TranscriptItemId::new(&signed.entry).map_err(|_| Error::Internal)?,
            before: text(found.before)?,
            matched: text(found.matched)?,
            after: text(found.after)?,
            before_cursor: cursors.0,
            after_cursor: cursors.1,
        })
    }

    fn file(&self, page: SearchPage) -> Result<TranscriptSearchPage, Error> {
        let wire = |point: SearchPoint, reverse| {
            self.cursor(
                SearchPosition::File {
                    high_water: page.observation.high_water,
                    version: page.observation.version,
                    record: point.record,
                    part: point.part,
                    window: point.window,
                    byte: point.byte,
                },
                reverse,
            )
        };
        let hits = page
            .hits
            .into_iter()
            .map(|found| {
                let reference = &found.reference;
                let origin = HitIdentity {
                    generation: reference.generation.clone(),
                    entry: reference.entry.to_string(),
                    part: reference.part,
                    source: HitSource::File {
                        version: page.observation.version,
                        point: reference.position.clone().into(),
                    },
                };
                let point = found.point;
                let cursors = (
                    wire(point, true)?,
                    wire(
                        SearchPoint {
                            byte: point.byte + 1,
                            ..point
                        },
                        false,
                    )?,
                );
                self.hit(found, origin, cursors)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.page(
            Some(page.generation),
            availability(page.partial),
            hits,
            page.next
                .map(|point| wire(point, self.reverse))
                .transpose()?,
        )
    }

    fn live(&self, page: LiveSearchPage) -> Result<TranscriptSearchPage, Error> {
        let stamp = &page.observation;
        let wire = |point: LiveSearchPoint, reverse| {
            self.cursor(self.live_position(point, stamp), reverse)
        };
        let hits = page
            .hits
            .into_iter()
            .map(|found| {
                let reference = &found.reference;
                let origin = HitIdentity {
                    generation: reference.generation.clone(),
                    entry: reference.entry.to_string(),
                    part: reference.part,
                    source: HitSource::Live {
                        turn: reference.turn.to_string(),
                        hash: reference.hash.to_string(),
                        anchor: Box::new(
                            self.live_anchor(found.point.page.clone(), &reference.generation),
                        ),
                        tail: stamp.tail.clone(),
                    },
                };
                let before = found.point.clone();
                let after = LiveSearchPoint {
                    byte: found.point.byte + 1,
                    ..found.point.clone()
                };
                self.hit(found, origin, (wire(before, true)?, wire(after, false)?))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.page(
            Some(stamp.generation.clone()),
            availability(page.partial),
            hits,
            page.next
                .map(|point| wire(point, self.reverse))
                .transpose()?,
        )
    }
}

struct HitIdentity {
    generation: String,
    entry: String,
    part: Option<u16>,
    source: HitSource,
}

impl Transcripts<'_> {
    /// One page of matches for `query` in the session's transcript, after `cursor`, for the
    /// browser's search and the managing transcript tool alike, with the event watermark the
    /// read observed. The actor must be allowed the session's transcript before the read and
    /// still after it, with the same source, or the page is refused as expired.
    pub async fn search(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        query: &str,
        cursor: Option<&str>,
        reverse: bool,
    ) -> Result<(TranscriptSearchPage, EventCursor), Error> {
        let literal = Literal::new(query).ok_or(Error::InvalidRequest)?;
        let scope = SearchScope {
            core: self.core,
            run: &run,
            session: &session,
            query: Sha256::digest(literal.folded()).into(),
            reverse,
        };
        let from = cursor.map(|token| scope.open(token)).transpose()?;
        let current = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let page = read_authorized(self, &scope, current.value.clone(), literal, from).await?;
        let confirmed = self.session(actor, run.clone(), session.clone()).await?;
        if current.value != confirmed.value {
            return Err(Error::CursorExpired);
        }
        Ok((page, current.cursor))
    }

    /// Where one sealed hit is in the transcript, still there, for the page read around it.
    pub async fn locate(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        hit: &str,
    ) -> Result<TranscriptSearchDestinationResponse, Error> {
        let core = self.core;
        let hit: Hit = core.decode_cursor(SEARCH_HIT_CURSOR, hit)?;
        hit.target.require(&run, &session)?;
        let current = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let (source, bookmark) = verify_hit(self, current.value.clone(), &hit).await?;
        let confirmed = self.session(actor, run.clone(), session.clone()).await?;
        if current.value != confirmed.value {
            return Err(Error::CursorExpired);
        }
        let locator = item_reference(
            core,
            &run,
            &session,
            &hit.generation,
            &parse(&hit.entry)?,
            &bookmark,
            None,
        )?;
        let parts_cursor = source
            .file()
            .and_then(|reference| reference.part.map(|index| (reference, index)))
            .map(|(reference, part)| {
                let mut entry = reference.clone();
                entry.part = None;
                parts_cursor(core, &run, &session, &entry, part)
            })
            .transpose()?;
        let content_ref = content::reference(core, &run, &session, &source)?;
        let content_cursor = (hit.offset > 0)
            .then(|| content::ranged_reference(core, &run, &session, &source, hit.offset))
            .transpose()?;
        Ok(Success {
            data: TranscriptSearchDestination {
                run_id: run.clone(),
                session_key: session.clone(),
                entry_id: TranscriptItemId::new(&hit.entry).map_err(|_| Error::Internal)?,
                generation: TranscriptGeneration::new(&hit.generation)
                    .map_err(|_| Error::Internal)?,
                locator,
                content_ref,
                content_cursor,
                parts_cursor,
                index: hit.part.map(|index| count(u64::from(index))).transpose()?,
                tool_call_id: hit
                    .tool
                    .map(|tool| TranscriptItemId::new(&tool).map_err(|_| Error::Internal))
                    .transpose()?,
                offset: count(hit.offset)?,
                output_bytes: hit.output_bytes.map(count).transpose()?,
                document: hit
                    .document
                    .map(|doc| {
                        Ok::<_, Error>(TranscriptSearchDocument {
                            sha256: ReportHash::new(&doc.sha256).map_err(|_| Error::Internal)?,
                            byte_start: count(doc.byte_start)?,
                            mode: doc.mode,
                            next_window_start: doc
                                .scanned
                                .next_window_start
                                .map(count)
                                .transpose()?,
                            source_start: doc.scanned.source_start.map(count).transpose()?,
                            source_end: doc.scanned.source_end.map(count).transpose()?,
                        })
                    })
                    .transpose()?,
                start_utf16: count(hit.start)?,
                end_utf16: count(hit.end)?,
                markdown: hit.markdown,
                matched: text(hit.matched)?,
                ordinal: count(hit.ordinal)?,
            },
            cursor: current.cursor,
        })
    }
}

async fn read_authorized(
    transcripts: &Transcripts<'_>,
    scope: &SearchScope<'_>,
    target: TranscriptSession,
    literal: Literal,
    from: Option<SearchPosition>,
) -> Result<TranscriptSearchPage, Error> {
    let reverse = scope.reverse;
    let live = match from {
        Some(SearchPosition::File {
            high_water,
            version,
            record,
            part,
            window,
            byte,
        }) => {
            let from = Some(SearchCursor {
                observation: SourceObservation {
                    high_water,
                    version,
                },
                point: SearchPoint {
                    record,
                    part,
                    window,
                    byte,
                },
            });
            let page = transcripts
                .files()
                .search(
                    target,
                    SearchQuery {
                        literal,
                        from,
                        reverse,
                    },
                )
                .await?
                .ok_or(Error::CursorExpired)?;
            return scope.file(page);
        }
        Some(SearchPosition::Live {
            page,
            tail,
            item,
            part,
            window,
            byte,
        }) => {
            if transcripts
                .files()
                .head(target.clone(), None)
                .await?
                .is_some()
            {
                return Err(Error::CursorExpired);
            }
            Some((
                LiveStamp {
                    generation: page.generation.clone(),
                    tail,
                },
                LiveSearchPoint {
                    page: page.position()?,
                    entry: item.map(LiveItemAnchor::open).transpose()?,
                    part,
                    window,
                    byte,
                },
            ))
        }
        None => {
            if let Some(page) = transcripts
                .files()
                .search(
                    target.clone(),
                    SearchQuery {
                        literal: literal.clone(),
                        from: None,
                        reverse,
                    },
                )
                .await?
            {
                return scope.file(page);
            }
            None
        }
    };
    let from_live = live.is_some();
    if let Some(reader) = transcripts.live()? {
        match reader
            .search(
                target,
                LiveSearchQuery {
                    literal,
                    from: live,
                    reverse,
                },
            )
            .await
        {
            Ok(page) => return scope.live(page),
            Err(Error::Unavailable | Error::NotFound) if !from_live => (),
            Err(error) => return Err(error),
        }
    }
    if from_live {
        return Err(Error::CursorExpired);
    }
    scope.page(None, TranscriptAvailability::Unavailable, Vec::new(), None)
}

async fn verify_hit(
    transcripts: &Transcripts<'_>,
    target: TranscriptSession,
    hit: &Hit,
) -> Result<(ContentReference, Bookmark), Error> {
    match &hit.source {
        HitSource::File { version, point } => {
            let observation = SourceObservation {
                high_water: point.high_water,
                version: *version,
            };
            let reference = FileContentRef {
                generation: hit.generation.clone(),
                entry: parse(&hit.entry)?,
                part: hit.part,
                position: point.clone().into(),
            };
            transcripts
                .files()
                .confirm_search_hit(target, observation, reference.clone())
                .await?;
            let bookmark = Bookmark::File(reference.position.clone());
            Ok((ContentReference::File(reference), bookmark))
        }
        HitSource::Live {
            turn,
            hash,
            anchor,
            tail,
        } => {
            if transcripts
                .files()
                .head(target.clone(), None)
                .await?
                .is_some()
            {
                return Err(Error::CursorExpired);
            }
            let reader = transcripts.live()?.ok_or(Error::Unavailable)?;
            let expected = LiveStamp {
                generation: hit.generation.clone(),
                tail: tail.clone(),
            };
            if reader.search_stamp(target.clone()).await? != expected {
                return Err(Error::CursorExpired);
            }
            let reference = LiveContentRef {
                generation: hit.generation.clone(),
                entry: parse(&hit.entry)?,
                part: hit.part,
                turn: parse(turn)?,
                hash: parse(hash)?,
            };
            reader
                .content(target.clone(), reference.clone(), hit.offset, 4)
                .await?;
            if reader.search_stamp(target).await? != expected {
                return Err(Error::CursorExpired);
            }
            Ok((
                ContentReference::Live(reference),
                Bookmark::Live(anchor.position()?),
            ))
        }
    }
}

fn availability(partial: bool) -> TranscriptAvailability {
    if partial {
        TranscriptAvailability::Partial
    } else {
        TranscriptAvailability::Available
    }
}

fn count(count: u64) -> Result<SafeCount, Error> {
    SafeCount::new(count).ok_or(Error::Internal)
}

fn text(text: String) -> Result<TranscriptText, Error> {
    TranscriptText::new(text).ok_or(Error::Internal)
}
