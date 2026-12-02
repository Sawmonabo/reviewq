use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::access::{Actor, AppError};
use reviewq_core::history::search::rpc::{
    RpcSearchEntry, RpcSearchPage, RpcSearchPoint, RpcSearchQuery,
};
use reviewq_core::history::search::{
    DocumentMatchMode, HistorySearch, SearchCursor, SearchHit, SearchPage, SearchPoint,
    SourceObservation,
};
use reviewq_core::history::{
    ContentReference, FileContentRef, HistoryBookmark, HistorySession, NativeRpcStamp,
    RpcContentRef,
};
use reviewq_core::reading::Literal;
use reviewq_protocol::api::transcripts::search::{
    TranscriptSearchDestination, TranscriptSearchDestinationResponse, TranscriptSearchDocument,
    TranscriptSearchHit, TranscriptSearchPage, TranscriptSearchResponse,
};
use reviewq_protocol::api::transcripts::{
    TranscriptAvailability, TranscriptSearchDocumentMode, TranscriptText,
};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::{
    ReportHash, RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Cursor, Entry, Point, ServiceEndpoint, content, explore, parts};
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};

const PAGE_TOKEN: &[u8] = b"reviewq-history-search-page-v3";
const HIT_TOKEN: &[u8] = b"reviewq-history-search-hit-v3";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchQuery {
    q: String,
    cursor: Option<String>,
    #[serde(default)]
    reverse: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocateQuery {
    hit: String,
}

#[derive(Serialize, Deserialize)]
struct Target {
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

    fn require(&self, run: &RunId, session: &SessionKey) -> Result<(), AppError> {
        if self.run != run.as_str() || self.session != session.as_str() {
            return Err(AppError::CursorExpired);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Continuation {
    target: Target,
    query: [u8; 32],
    reverse: bool,
    position: Position,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum Position {
    File {
        high_water: u64,
        version: [u8; 32],
        record: u64,
        part: u16,
        window: Option<u64>,
        byte: u64,
    },
    Rpc {
        page: Box<Cursor>,
        tail: Option<String>,
        item: Option<RpcEntryAnchor>,
        part: u16,
        window: Option<u64>,
        byte: u64,
    },
}

#[derive(Serialize, Deserialize)]
struct RpcEntryAnchor {
    id: String,
    hash: String,
    page_size: u16,
}

impl RpcEntryAnchor {
    fn open(self) -> Result<RpcSearchEntry, AppError> {
        Ok(RpcSearchEntry {
            id: parse(&self.id)?,
            hash: parse(&self.hash)?,
            page_size: self.page_size,
        })
    }
}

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
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum HitSource {
    File {
        version: [u8; 32],
        point: Point,
    },
    Rpc {
        turn: String,
        hash: String,
        anchor: Box<Cursor>,
        tail: Option<String>,
    },
}

struct SearchScope<'a> {
    endpoint: &'a ServiceEndpoint,
    run: &'a RunId,
    session: &'a SessionKey,
    query: [u8; 32],
    reverse: bool,
}

impl SearchScope<'_> {
    fn cursor(&self, position: Position, reverse: bool) -> Result<TranscriptCursor, AppError> {
        seal(
            self.endpoint,
            PAGE_TOKEN,
            &Continuation {
                target: Target::new(self.run, self.session),
                query: self.query,
                reverse,
                position,
            },
        )
    }

    fn rpc_position(&self, point: RpcSearchPoint, stamp: &NativeRpcStamp) -> Position {
        Position::Rpc {
            page: Box::new(self.rpc_anchor(point.page, &stamp.generation)),
            tail: stamp.tail.clone(),
            item: point.entry.map(|entry| RpcEntryAnchor {
                id: entry.id.to_string(),
                hash: entry.hash.to_string(),
                page_size: entry.page_size,
            }),
            part: point.part,
            window: point.window,
            byte: point.byte,
        }
    }

    fn rpc_anchor(&self, page: reviewq_core::history::NativePosition, generation: &str) -> Cursor {
        Cursor::new(self.run, self.session, generation, (32, 64 * 1024), page)
    }

    fn open(&self, input: &str) -> Result<Position, AppError> {
        let saved: Continuation = self.endpoint.decode_cursor(PAGE_TOKEN, input)?;
        saved.target.require(self.run, self.session)?;
        if saved.query != self.query || saved.reverse != self.reverse {
            return Err(AppError::CursorExpired);
        }
        Ok(saved.position)
    }

    fn page(
        &self,
        generation: Option<String>,
        availability: TranscriptAvailability,
        hits: Vec<TranscriptSearchHit>,
        next_cursor: Option<TranscriptCursor>,
    ) -> Result<TranscriptSearchPage, AppError> {
        Ok(TranscriptSearchPage {
            run_id: self.run.clone(),
            session_key: self.session.clone(),
            generation: generation
                .map(|value| TranscriptGeneration::new(&value).map_err(|_| AppError::Internal))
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
    ) -> Result<TranscriptSearchHit, AppError> {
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
                },
            }),
            matched: found.matched.clone(),
            ordinal: found.ordinal,
        };
        Ok(TranscriptSearchHit {
            hit: seal(self.endpoint, HIT_TOKEN, &signed)?,
            entry_id: TranscriptItemId::new(&signed.entry).map_err(|_| AppError::Internal)?,
            before: text(found.before)?,
            matched: text(found.matched)?,
            after: text(found.after)?,
            before_cursor: cursors.0,
            after_cursor: cursors.1,
        })
    }

    fn file(&self, page: SearchPage) -> Result<TranscriptSearchPage, AppError> {
        let wire = |point: SearchPoint, reverse| {
            self.cursor(
                Position::File {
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

    fn rpc(&self, page: RpcSearchPage) -> Result<TranscriptSearchPage, AppError> {
        let stamp = &page.observation;
        let wire =
            |point: RpcSearchPoint, reverse| self.cursor(self.rpc_position(point, stamp), reverse);
        let hits = page
            .hits
            .into_iter()
            .map(|found| {
                let reference = &found.reference;
                let origin = HitIdentity {
                    generation: reference.generation.clone(),
                    entry: reference.entry.to_string(),
                    part: reference.part,
                    source: HitSource::Rpc {
                        turn: reference.turn.to_string(),
                        hash: reference.hash.to_string(),
                        anchor: Box::new(
                            self.rpc_anchor(found.point.page.clone(), &reference.generation),
                        ),
                        tail: stamp.tail.clone(),
                    },
                };
                let before = found.point.clone();
                let after = RpcSearchPoint {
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

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<SearchQuery>,
) -> Result<Json<TranscriptSearchResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let (page, watermark) = search(
        &entry,
        actor,
        parse(&run)?,
        parse(&session)?,
        &input.q,
        input.cursor.as_deref(),
        input.reverse,
    )
    .await?;
    Ok(Json(success(page, watermark)?))
}

/// One page of matches for `query` in the session's transcript, after `cursor`, for the
/// browser's search and the managing transcript tool alike, with the event watermark the read
/// observed. The actor must be allowed the session's history before the read and still after
/// it, with the same source, or the page is refused as expired.
pub(in crate::entry) async fn search(
    entry: &Entry,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    query: &str,
    cursor: Option<&str>,
    reverse: bool,
) -> Result<(TranscriptSearchPage, EventCursor), AppError> {
    let literal = Literal::new(query).ok_or(AppError::InvalidRequest)?;
    let scope = SearchScope {
        endpoint: &entry.auth.endpoint,
        run: &run,
        session: &session,
        query: Sha256::digest(literal.folded()).into(),
        reverse,
    };
    let from = cursor.map(|token| scope.open(token)).transpose()?;
    let current = entry
        .store
        .history_session(actor.clone(), run.clone(), session.clone())
        .await?;
    let page = read_authorized(entry, &scope, current.value.clone(), literal, from).await?;
    let confirmed = entry
        .store
        .history_session(actor, run.clone(), session.clone())
        .await?;
    if current.value != confirmed.value {
        return Err(AppError::CursorExpired);
    }
    Ok((page, current.cursor))
}

async fn read_authorized(
    entry: &Entry,
    scope: &SearchScope<'_>,
    target: HistorySession,
    literal: Literal,
    from: Option<Position>,
) -> Result<TranscriptSearchPage, AppError> {
    let reverse = scope.reverse;
    let rpc = match from {
        Some(Position::File {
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
            let page = entry
                .file_history
                .search(
                    target,
                    HistorySearch {
                        literal,
                        from,
                        reverse,
                    },
                )
                .await?
                .ok_or(AppError::CursorExpired)?;
            return scope.file(page);
        }
        Some(Position::Rpc {
            page,
            tail,
            item,
            part,
            window,
            byte,
        }) => {
            if entry
                .file_history
                .head(target.clone(), None)
                .await?
                .is_some()
            {
                return Err(AppError::CursorExpired);
            }
            Some((
                NativeRpcStamp {
                    generation: page.generation.clone(),
                    tail,
                },
                RpcSearchPoint {
                    page: page.native_position()?,
                    entry: item.map(RpcEntryAnchor::open).transpose()?,
                    part,
                    window,
                    byte,
                },
            ))
        }
        None => {
            if let Some(page) = entry
                .file_history
                .search(
                    target.clone(),
                    HistorySearch {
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
    let from_rpc = rpc.is_some();
    if let Some(host) = entry.host.as_ref() {
        match host
            .history_search(
                target,
                RpcSearchQuery {
                    literal,
                    from: rpc,
                    reverse,
                },
            )
            .await
        {
            Ok(page) => return scope.rpc(page),
            Err(AppError::Unavailable | AppError::NotFound) if !from_rpc => (),
            Err(error) => return Err(error),
        }
    }
    if from_rpc {
        return Err(AppError::CursorExpired);
    }
    scope.page(None, TranscriptAvailability::Unavailable, Vec::new(), None)
}

pub(super) async fn locate(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<LocateQuery>,
) -> Result<Json<TranscriptSearchDestinationResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let endpoint = &entry.auth.endpoint;
    let hit: Hit = endpoint.decode_cursor(HIT_TOKEN, &input.hit)?;
    hit.target.require(&run, &session)?;
    let current = entry
        .store
        .history_session(actor.clone(), run.clone(), session.clone())
        .await?;
    let (source, bookmark) = verify_hit(&entry, current.value.clone(), &hit).await?;
    let confirmed = entry
        .store
        .history_session(actor, run.clone(), session.clone())
        .await?;
    if current.value != confirmed.value {
        return Err(AppError::CursorExpired.into());
    }
    let locator = explore::entry_locator(
        endpoint,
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
            parts::cursor(endpoint, &run, &session, &entry, part)
        })
        .transpose()?;
    let content_ref = content::reference(endpoint, &run, &session, &source)?;
    let content_cursor = (hit.offset > 0)
        .then(|| content::ranged_reference(endpoint, &run, &session, &source, hit.offset))
        .transpose()?;
    Ok(Json(success(
        TranscriptSearchDestination {
            run_id: run.clone(),
            session_key: session.clone(),
            entry_id: TranscriptItemId::new(&hit.entry).map_err(|_| AppError::Internal)?,
            generation: TranscriptGeneration::new(&hit.generation)
                .map_err(|_| AppError::Internal)?,
            locator,
            content_ref,
            content_cursor,
            parts_cursor,
            native_index: hit.part.map(|index| count(u64::from(index))).transpose()?,
            tool_call_id: hit
                .tool
                .map(|tool| TranscriptItemId::new(&tool).map_err(|_| AppError::Internal))
                .transpose()?,
            offset: count(hit.offset)?,
            output_bytes: hit.output_bytes.map(count).transpose()?,
            document: hit
                .document
                .map(|doc| {
                    Ok::<_, AppError>(TranscriptSearchDocument {
                        sha256: ReportHash::new(&doc.sha256).map_err(|_| AppError::Internal)?,
                        byte_start: count(doc.byte_start)?,
                        mode: doc.mode,
                    })
                })
                .transpose()?,
            start_utf16: count(hit.start)?,
            end_utf16: count(hit.end)?,
            markdown: hit.markdown,
            matched: text(hit.matched)?,
            ordinal: count(hit.ordinal)?,
        },
        current.cursor,
    )?))
}

async fn verify_hit(
    entry: &Entry,
    target: HistorySession,
    hit: &Hit,
) -> Result<(ContentReference, HistoryBookmark), AppError> {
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
            entry
                .file_history
                .confirm_search_hit(target, observation, reference.clone())
                .await?;
            let bookmark = HistoryBookmark::File(reference.position.clone());
            Ok((ContentReference::File(reference), bookmark))
        }
        HitSource::Rpc {
            turn,
            hash,
            anchor,
            tail,
        } => {
            if entry
                .file_history
                .head(target.clone(), None)
                .await?
                .is_some()
            {
                return Err(AppError::CursorExpired);
            }
            let host = entry.host.as_ref().ok_or(AppError::Unavailable)?;
            let expected = NativeRpcStamp {
                generation: hit.generation.clone(),
                tail: tail.clone(),
            };
            if host.history_search_stamp(target.clone()).await? != expected {
                return Err(AppError::CursorExpired);
            }
            let reference = RpcContentRef {
                generation: hit.generation.clone(),
                entry: parse(&hit.entry)?,
                part: hit.part,
                turn: parse(turn)?,
                hash: parse(hash)?,
            };
            host.history_content(target.clone(), reference.clone(), hit.offset, 4)
                .await?;
            if host.history_search_stamp(target).await? != expected {
                return Err(AppError::CursorExpired);
            }
            Ok((
                ContentReference::Rpc(reference),
                HistoryBookmark::Rpc(anchor.native_position()?),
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

fn seal(
    endpoint: &ServiceEndpoint,
    purpose: &[u8],
    value: &impl Serialize,
) -> Result<TranscriptCursor, AppError> {
    TranscriptCursor::new(&endpoint.encode_cursor(purpose, value)?).map_err(|_| AppError::Internal)
}

fn count(count: u64) -> Result<SafeCount, AppError> {
    SafeCount::new(count).ok_or(AppError::Internal)
}

fn text(text: String) -> Result<TranscriptText, AppError> {
    TranscriptText::new(text).ok_or(AppError::Internal)
}
