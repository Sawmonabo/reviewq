//! The transcript routes: a session's history pages, its content and document windows, its
//! parts, navigation, plan and result, its search and the live stream.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{Stream, stream};
use reviewq_core::Error;
use reviewq_core::markdown::{MAX_WINDOW_JSON_BYTES, project_table, remove_tables};
use reviewq_core::providers::agents::identity::SessionTarget;
use reviewq_core::reports::DISPLAY_INDEX_FORMAT;
use reviewq_core::transcripts::document::{Window, WindowRead, WindowResult};
use reviewq_core::transcripts::{
    ContentRequest, DEFAULT_PAGE_BYTES, NavigationRequest, PageRequest, StreamEvent,
    StreamEventKind,
};
use reviewq_protocol::api::markdown::MarkdownScanResponse;
use reviewq_protocol::api::transcripts::navigation::TranscriptPlanResponse;
use reviewq_protocol::api::transcripts::search::{
    TranscriptSearchDestinationResponse, TranscriptSearchResponse,
};
use reviewq_protocol::api::transcripts::{
    Direction, TranscriptContentResponse, TranscriptDocument, TranscriptDocumentResult,
    TranscriptPartPageResponse, TranscriptResultResponse, TranscriptText,
};
use reviewq_protocol::ids::{RunId, SessionKey, TranscriptGeneration, TranscriptItemId};
use serde::{Deserialize, Serialize};

use crate::diagrams::hints::{client_font, decorate_window, observe};
use crate::diagrams::inline::InlineDisplay;
use crate::diagrams::{Owner, TranscriptWindowOwner};
use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiPath as Path, ApiQuery as Query, BrowserRead};
use crate::http::reply::{count, parse, success};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HistoryQuery {
    limit: Option<u16>,
    cursor: Option<String>,
    around_id: Option<String>,
    locator: Option<String>,
    direction: Option<Direction>,
}

impl From<HistoryQuery> for PageRequest {
    fn from(query: HistoryQuery) -> Self {
        Self {
            limit: query.limit,
            cursor: query.cursor,
            around_id: query.around_id,
            locator: query.locator,
            direction: query.direction,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentQuery {
    #[serde(rename = "ref")]
    reference: String,
    cursor: Option<String>,
}

impl From<ContentQuery> for ContentRequest {
    fn from(query: ContentQuery) -> Self {
        Self {
            reference: query.reference,
            cursor: query.cursor,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct WindowQuery {
    #[serde(rename = "ref")]
    reference: String,
    byte_offset: Option<u64>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanQuery {
    #[serde(rename = "ref")]
    reference: String,
    sha256: String,
    near: u64,
    definitions: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarkdownQuery {
    #[serde(rename = "ref")]
    reference: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NavRequest {
    cursor: Option<String>,
    overview_cursor: Option<String>,
    max_groups: Option<u16>,
    limit: Option<u16>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Delta<'a> {
    run_id: &'a str,
    session_key: &'a str,
    generation: &'a str,
    turn_id: &'a str,
    entry_id: &'a str,
    block: u16,
    offset: u64,
    text: &'a str,
    provisional: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Notice<'a> {
    run_id: &'a str,
    session_key: &'a str,
    generation: Option<&'a str>,
    availability: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    cursor: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchQuery {
    q: String,
    cursor: Option<String>,
    #[serde(default)]
    reverse: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocateQuery {
    hit: String,
}

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/parts",
            get(parts),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/navigation",
            get(navigation),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/plan",
            get(plan),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/result",
            get(result),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/stream",
            get(live),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/search",
            get(search),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/search/locate",
            get(locate),
        )
}

pub(crate) async fn page(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    let budget = if query.limit.is_some() {
        256 * 1024
    } else {
        DEFAULT_PAGE_BYTES
    };
    let (run, session) = (parse(&run)?, parse(&session)?);
    let display = InlineDisplay {
        entry: &entry,
        actor: &actor,
        run: &run,
        session: &session,
        font: client_font(&headers),
    };
    let body = entry
        .core
        .transcripts()
        .page(
            actor.clone(),
            (run.clone(), session.clone()),
            query.into(),
            budget,
            Some(&display),
        )
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

pub(crate) async fn content(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<ContentQuery>,
) -> Result<Json<TranscriptContentResponse>, ApiError> {
    let source = input.reference.clone();
    let mut result = entry
        .core
        .transcripts()
        .content(
            actor.clone(),
            parse(&run)?,
            parse(&session)?,
            input.into(),
            64 * 1024,
        )
        .await?;
    if result.data.complete && result.data.offset.get() == 0 && !result.data.reset {
        result.data.display = observe(
            &entry,
            &actor,
            Owner::Transcript {
                run,
                session,
                source,
                window: None,
            },
            result.data.text.as_str(),
            client_font(&headers).as_ref(),
        );
    }
    Ok(Json(result))
}

pub(crate) async fn document(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<WindowQuery>,
) -> Result<Response, ApiError> {
    let address = (parse(&run)?, parse(&session)?);
    let WindowRead {
        item,
        generation,
        window: verified,
    } = entry
        .core
        .transcripts()
        .document_window(
            actor.clone(),
            address,
            &query.reference,
            (query.byte_offset, query.sha256.as_deref()),
        )
        .await?;
    let Window {
        hash,
        bytes,
        byte_length,
        table_start,
        previous,
        next,
        result,
    } = verified.value;
    let font = client_font(&headers);
    let drawing_owner = |byte_start| Owner::Transcript {
        run: run.clone(),
        session: session.clone(),
        source: query.reference.clone(),
        window: Some(TranscriptWindowOwner {
            byte_start,
            sha256: hash.to_string(),
        }),
    };
    let result = match result {
        WindowResult::Ready(blocks) => TranscriptDocumentResult::Ready {
            blocks: decorate_window(
                &entry,
                &actor,
                blocks,
                &drawing_owner,
                font.as_ref(),
                Some(8),
                None,
            )
            .await?,
        },
        WindowResult::Table(page) => TranscriptDocumentResult::Table {
            page: project_table(page)?,
        },
        WindowResult::Canonical(_) => return Err(Error::Internal.into()),
        WindowResult::Source {
            reason,
            markdown,
            canonical,
        } => {
            let display = (bytes.start == 0 && bytes.end == byte_length)
                .then(|| observe(&entry, &actor, drawing_owner(0), &markdown, font.as_ref()))
                .flatten();
            TranscriptDocumentResult::Source {
                reason,
                canonical: canonical.then_some(true),
                markdown: TranscriptText::new(markdown).ok_or(Error::Internal)?,
                display,
            }
        }
    };
    let mut response = success(
        TranscriptDocument {
            run_id: RunId::new(&run).map_err(|_| Error::Internal)?,
            session_key: SessionKey::new(&session).map_err(|_| Error::Internal)?,
            entry_id: TranscriptItemId::new(&item).map_err(|_| Error::Internal)?,
            generation: TranscriptGeneration::new(&generation).map_err(|_| Error::Internal)?,
            sha256: hash.clone(),
            index_format: count(u64::from(DISPLAY_INDEX_FORMAT))?,
            byte_length: count(byte_length)?,
            table_start: table_start.map(count).transpose()?,
            byte_start: count(bytes.start)?,
            byte_end: count(bytes.end)?,
            previous_byte: previous.map(count).transpose()?,
            next_byte: next.map(count).transpose()?,
            result,
        },
        verified.cursor,
    )?;
    let mut bytes = serde_json::to_vec(&response).map_err(|_| Error::Internal)?;
    if bytes.len() > MAX_WINDOW_JSON_BYTES
        && let TranscriptDocumentResult::Ready { blocks } = &mut response.data.result
    {
        remove_tables(blocks);
        bytes = serde_json::to_vec(&response).map_err(|_| Error::Internal)?;
    }
    if bytes.len() > MAX_WINDOW_JSON_BYTES {
        return Err(Error::Internal.into());
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}

/// Windows of a document past the reader's limits around one byte, from the scan the service
/// keeps for its text.
pub(crate) async fn scan(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<ScanQuery>,
) -> Result<Json<MarkdownScanResponse>, ApiError> {
    let address = (parse(&run)?, parse(&session)?);
    let answer = entry
        .core
        .transcripts()
        .document_scan(
            actor,
            address,
            &query.reference,
            (query.near, &query.sha256, query.definitions),
        )
        .await?;
    Ok(Json(success(answer.value, answer.cursor)?))
}

pub(crate) async fn markdown(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<MarkdownQuery>,
) -> Result<Response, ApiError> {
    let address = (parse(&run)?, parse(&session)?);
    let (markdown, hash) = entry
        .core
        .transcripts()
        .document_markdown(actor, address, &query.reference, &query.sha256)
        .await?;
    let etag = format!("\"{hash}\"");
    Ok((
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::ETAG, etag.as_str()),
        ],
        markdown,
    )
        .into_response())
}

pub(crate) async fn navigation(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<NavRequest>,
) -> Result<Response, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let bytes = entry
        .core
        .transcripts()
        .navigation(
            actor,
            (run, session),
            NavigationRequest {
                cursor: query.cursor,
                overview_cursor: query.overview_cursor,
                max_groups: query.max_groups,
                limit: query.limit,
            },
        )
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

pub(crate) async fn plan(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TranscriptPlanResponse>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let plan = entry.core.transcripts().plan(actor, run, session).await?;
    Ok(Json(plan))
}

/// The live stream. The browser check runs first, as on every read, and again with the same
/// headers before every event; the stream ends when they no longer pass.
pub(crate) async fn live(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let source = entry
        .core
        .transcripts()
        .session(actor, run, session)
        .await?
        .value;
    let permit = entry
        .event_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    let reader = entry.clone();
    let feed = entry.core.transcripts().stream(
        source,
        Box::new(move || reader.auth.browser_actor(&headers, false).ok()),
        entry.shutdown.clone(),
    )?;
    let events = stream::unfold((feed, permit), |(mut feed, permit)| async move {
        let event = feed.next().await?;
        let event = sse_event(feed.target(), event).ok()?;
        Some((Ok(event), (feed, permit)))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn sse_event(target: &SessionTarget, event: StreamEvent) -> Result<Event, axum::Error> {
    let (run, session) = (target.run_id(), target.session_key());
    match event {
        StreamEvent::Notice {
            kind,
            generation,
            availability,
        } => Event::default().event(kind.as_str()).json_data(&Notice {
            run_id: run.as_str(),
            session_key: session.as_str(),
            generation: generation.as_deref(),
            availability: availability.as_str(),
        }),
        StreamEvent::Delta {
            generation,
            fragment,
        } => Event::default()
            .event(StreamEventKind::Delta.as_str())
            .json_data(&Delta {
                run_id: run.as_str(),
                session_key: session.as_str(),
                generation: &generation,
                turn_id: fragment.turn.as_str(),
                entry_id: fragment.entry.as_str(),
                block: 0,
                offset: fragment.offset,
                text: &fragment.text,
                provisional: true,
            }),
    }
}

pub(crate) async fn parts(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(request): Query<Request>,
) -> Result<Json<TranscriptPartPageResponse>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let display = InlineDisplay {
        entry: &entry,
        actor: &actor,
        run: &run,
        session: &session,
        font: client_font(&headers),
    };
    let page = entry
        .core
        .transcripts()
        .parts(
            actor.clone(),
            (run.clone(), session.clone()),
            &request.cursor,
            Some(&display),
        )
        .await?;
    Ok(Json(page))
}

pub(crate) async fn result(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TranscriptResultResponse>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let display = InlineDisplay {
        entry: &entry,
        actor: &actor,
        run: &run,
        session: &session,
        font: client_font(&headers),
    };
    let result = entry
        .core
        .transcripts()
        .result(
            actor.clone(),
            (run.clone(), session.clone()),
            Some(&display),
        )
        .await?;
    Ok(Json(result))
}

pub(crate) async fn search(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<SearchQuery>,
) -> Result<Json<TranscriptSearchResponse>, ApiError> {
    let (page, watermark) = entry
        .core
        .transcripts()
        .search(
            actor,
            (parse(&run)?, parse(&session)?),
            &input.q,
            input.cursor.as_deref(),
            input.reverse,
        )
        .await?;
    Ok(Json(success(page, watermark)?))
}

pub(crate) async fn locate(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<LocateQuery>,
) -> Result<Json<TranscriptSearchDestinationResponse>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let destination = entry
        .core
        .transcripts()
        .locate(actor, (run, session), &input.hit)
        .await?;
    Ok(Json(destination))
}
