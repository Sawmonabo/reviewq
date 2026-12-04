//! The report routes: a run's report, its versions, history, context, sections and source,
//! the Findings window and tables, the quote resolver, and the dispositions, viewed mark and
//! feedback.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::stream::try_unfold;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::markdown::{MAX_WINDOW_JSON_BYTES, attach, project_layout, remove_tables};
use reviewq_core::page_fit::fit_page;
use reviewq_core::reports::{
    self as app, ContextKey, ContextPosition, ContextRequest, DISPLAY_INDEX_FORMAT,
    DisplayWindowPosition, DisplayWindowState, FindingSelection, HistoryPosition, PageLimit,
};
use reviewq_core::sessions::MessageBody;
use reviewq_core::sessions::messages::feedback_reference;
use reviewq_protocol::api::reports::table::ReportTableResponse;
use reviewq_protocol::api::reports::{
    self as dto, QuoteResolveRequest, ReportReference, ResolvedQuote,
};
use reviewq_protocol::api::sessions::DeliveryReceiptResponse;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{PageCursor, ReceiptId, RunId};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::tools::managing::FindingState;
use serde::{Deserialize, Serialize};

use crate::diagrams::Owner;
use crate::diagrams::hints::{client_font, decorate_window, observe};
use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{
    ApiBytes, ApiJson, ApiPath as Path, ApiQuery as Query, BrowserRead, BrowserWrite,
};
use crate::http::reply::{count, parse, success};

const PAGE_BYTES: usize = 64 * 1024;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Summary,
    Markdown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewQuery {
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SectionQuery {
    receipt_id: Option<String>,
    offset: Option<u64>,
    characters: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadQuery {
    download: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    cursor: Option<String>,
    limit: Option<u16>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Collection {
    #[default]
    Dispositions,
    Findings,
    Changes,
    Sections,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ContextQuery {
    cursor: Option<String>,
    limit: Option<u16>,
    receipt_id: Option<String>,
    #[serde(default)]
    collection: Collection,
}

#[derive(Deserialize, Serialize)]
struct HistoryCursor(i64, String);

#[derive(Deserialize, Serialize)]
struct ContextCursor {
    receipt: String,
    hash: String,
    revision: u64,
    key: CursorKey,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CursorKey {
    Identity(String),
    Offset(u64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TableQuery {
    sha256: String,
    #[serde(default)]
    byte_offset: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ScanQuery {
    sha256: String,
    after: Option<u64>,
    from: Option<u64>,
    to: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WindowQuery {
    sha256: String,
    byte_offset: Option<u64>,
    byte_end: Option<u64>,
    table_byte_end: Option<u64>,
    cursor: Option<String>,
    #[serde(default)]
    layout: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum WindowCursor {
    Before(u32),
    After(u32),
}

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/runs/{run_id}/report/dispositions", put(set_disposition))
        .route("/runs/{run_id}/report/viewed", post(viewed))
        .route(
            "/runs/{run_id}/report/feedback",
            post(feedback).layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route("/runs/{run_id}/report", get(current))
        .route("/runs/{run_id}/report/history", get(history))
        .route("/runs/{run_id}/report/context", get(context))
        .route("/runs/{run_id}/report/section", get(section))
        .route("/runs/{run_id}/report/versions/{receipt}", get(version))
        .route(
            "/runs/{run_id}/report/versions/{receipt}/window",
            get(read_window),
        )
        .route(
            "/runs/{run_id}/report/versions/{receipt}/table",
            get(read_table),
        )
        .route(
            "/runs/{run_id}/report/versions/{receipt}/scan",
            get(read_scan),
        )
        .route(
            "/runs/{run_id}/report/versions/{receipt}/quote/resolve",
            post(resolve_quote).layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route(
            "/runs/{run_id}/report/versions/{receipt}/source",
            get(source),
        )
}

async fn current(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path(run): Path<String>,
    Query(query): Query<ViewQuery>,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    view(entry, actor, &headers, parse(&run)?, None, query.view).await
}

async fn version(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<ViewQuery>,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    view(
        entry,
        actor,
        &headers,
        parse(&run)?,
        Some(parse(&receipt)?),
        query.view,
    )
    .await
}

async fn view(
    entry: Arc<ApiState>,
    actor: Actor,
    headers: &HeaderMap,
    run: RunId,
    receipt: Option<ReceiptId>,
    view: View,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    let font = client_font(headers);
    let stored = entry
        .core
        .reports()
        .read_version(
            actor.clone(),
            run.clone(),
            receipt,
            matches!(view, View::Markdown),
        )
        .await?;
    let mut body = stored.value;
    let mut display = None;
    if let Some((report, markdown)) = body.report.as_ref().zip(body.markdown.as_deref()) {
        display = observe(
            &entry,
            &actor,
            Owner::report(
                &run,
                report.reference.receipt_id.as_str(),
                &report.reference.sha256,
            ),
            markdown,
            font.as_ref(),
        );
        if let Some(table) = entry.core.markdown().document_table(markdown).await {
            attach(&mut display, table);
        }
    }
    body.display = display;
    Ok(Json(success(body, stored.cursor)?))
}

async fn history(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(run): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    let limit = PageLimit::new(query.limit)?;
    let scope = format!("browser-report-history:{}:{run}", limit.get());
    let core = &entry.core;
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| {
            let HistoryCursor(time, receipt) = core.decode_cursor(scope.as_bytes(), cursor)?;
            Ok::<_, Error>(HistoryPosition {
                published_at_ms: time,
                receipt_id: parse(&receipt)?,
            })
        })
        .transpose()?;
    let stored = core
        .reports()
        .read_history(actor, parse(&run)?, after, limit)
        .await?;
    let data = stored.value;
    Ok(page_reply(
        &data.items,
        data.more,
        stored.cursor,
        |position| {
            let position = HistoryCursor(position.published_at_ms, position.receipt_id.to_string());
            PageCursor::new(&core.encode_cursor(scope.as_bytes(), &position)?)
                .map_err(|_| Error::Internal)
        },
        |page| dto::ReportHistory {
            page,
            current_receipt_id: data.current_receipt_id.clone(),
            delivery: data.delivery.clone(),
        },
    )?)
}

async fn context(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(run): Path<String>,
    Query(query): Query<ContextQuery>,
) -> Result<Response, ApiError> {
    let limit = PageLimit::new(query.limit)?;
    let collection = match query.collection {
        Collection::Dispositions => app::Collection::Dispositions,
        Collection::Findings => app::Collection::Findings,
        Collection::Changes => app::Collection::Changes,
        Collection::Sections => app::Collection::Sections,
    };
    let scope = format!(
        "browser-report-context:{collection:?}:{}:{run}",
        limit.get()
    );
    let core = &entry.core;
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| {
            let page: ContextCursor = core.decode_cursor(scope.as_bytes(), cursor)?;
            Ok::<_, Error>(ContextPosition {
                report: dto::ReportReference {
                    receipt_id: parse(&page.receipt)?,
                    sha256: parse(&page.hash)?,
                },
                disposition_version: Revision::try_from(page.revision)
                    .map_err(|_| Error::CursorExpired)?,
                key: match page.key {
                    CursorKey::Identity(value) => ContextKey::Identity(value),
                    CursorKey::Offset(value) => ContextKey::Offset(value),
                },
            })
        })
        .transpose()?;
    let receipt = query.receipt_id.as_deref().map(parse).transpose()?;
    let stored = core
        .reports()
        .read_context(
            actor,
            parse(&run)?,
            ContextRequest {
                receipt,
                collection,
                findings: FindingSelection {
                    state: FindingState::Open,
                    kind: None,
                    full_text: false,
                },
                after,
                limit,
            },
        )
        .await?;
    let data = stored.value;
    Ok(page_reply(
        &data.items,
        data.more,
        stored.cursor,
        |key| {
            let report = data.report.as_ref().ok_or(Error::Internal)?;
            let position = ContextCursor {
                receipt: report.receipt_id.to_string(),
                hash: report.sha256.to_string(),
                revision: data.disposition_version.get(),
                key: match key {
                    ContextKey::Identity(value) => CursorKey::Identity(value.clone()),
                    ContextKey::Offset(value) => CursorKey::Offset(*value),
                },
            };
            PageCursor::new(&core.encode_cursor(scope.as_bytes(), &position)?)
                .map_err(|_| Error::Internal)
        },
        |page| dto::ReportContext {
            page,
            base_report: data.report.clone(),
            user_disposition_version: data.disposition_version,
        },
    )?)
}

async fn section(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(run): Path<String>,
    Query(query): Query<SectionQuery>,
) -> Result<Json<Success<dto::ReportSection>>, ApiError> {
    let receipt = query.receipt_id.as_deref().map(parse).transpose()?;
    let stored = entry
        .core
        .reports()
        .read_section(
            actor,
            parse(&run)?,
            receipt,
            query.offset.unwrap_or(0),
            query.characters.unwrap_or(6000),
        )
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn source(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    if query.download != 1 {
        return Err(Error::InvalidRequest.into());
    }
    let run: RunId = parse(&run)?;
    let receipt: ReceiptId = parse(&receipt)?;
    let stored = entry
        .core
        .reports()
        .read_version(actor.clone(), run.clone(), Some(receipt), false)
        .await?;
    let report = stored.value.report.ok_or(Error::NotFound)?;
    let etag = format!("\"{}\"", report.reference.sha256);
    if headers
        .get(header::IF_MATCH)
        .is_some_and(|value| value.as_bytes() != etag.as_bytes())
    {
        return Err(Error::PreconditionFailed.into());
    }
    let len = report.stats.byte_length.get();
    let receipt_value = report.reference.receipt_id.to_string();
    let reference = report.reference;
    let body = Body::from_stream(try_unfold((0_u64, len), move |(ordinal, remaining)| {
        let (entry, actor, run, reference) =
            (entry.clone(), actor.clone(), run.clone(), reference.clone());
        async move {
            if remaining == 0 {
                return Ok(None);
            }
            let chunk = entry
                .core
                .reports()
                .read_chunk(actor, run, reference, ordinal)
                .await?
                .ok_or(Error::Internal)?;
            let next = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(Error::Internal)?;
            Ok::<_, Error>(Some((chunk, (ordinal + 1, next))))
        }
    }));
    Response::builder()
        .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=review-report.md",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_LENGTH, len)
        .header(header::ETAG, etag)
        .header("x-reviewq-report-receipt", receipt_value)
        .body(body)
        .map_err(|_| Error::Internal.into())
}

/// The JSON reply of the longest prefix of `items`, halved until it fits in `PAGE_BYTES`, with
/// a cursor after its last item when more items follow it.
fn page_reply<'a, T, K, D: Serialize>(
    items: &'a [(T, K)],
    has_more: bool,
    watermark: EventCursor,
    encode_cursor: impl Fn(&K) -> Result<PageCursor, Error>,
    project: impl Fn(Page<&'a T>) -> D,
) -> Result<Response, Error> {
    let build = |length: usize| {
        let prefix = &items[..length];
        let next = if has_more || length < items.len() {
            Some(encode_cursor(
                &prefix.last().ok_or(Error::PayloadTooLarge)?.1,
            )?)
        } else {
            None
        };
        let projection =
            Page::new(prefix.iter().map(|row| &row.0).collect(), next).ok_or(Error::Internal)?;
        serde_json::to_vec(&success(project(projection), watermark)?).map_err(|_| Error::Internal)
    };
    let body = fit_page(items.len(), build, |body| Ok(body.len() <= PAGE_BYTES))?;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .map_err(|_| Error::Internal)
}

async fn set_disposition(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path(run): Path<String>,
    ApiJson(input): ApiJson<dto::DispositionRequest>,
) -> Result<Json<Success<dto::DispositionReceipt>>, ApiError> {
    let stored = entry
        .core
        .reports()
        .set_disposition(actor, parse(&run)?, input)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn viewed(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path(run): Path<String>,
    ApiJson(input): ApiJson<dto::ViewedRequest>,
) -> Result<Json<Success<dto::ViewedReceipt>>, ApiError> {
    let stored = entry
        .core
        .reports()
        .mark_viewed(actor, parse(&run)?, input)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn feedback(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path(run): Path<String>,
    ApiBytes(bytes): ApiBytes,
) -> Result<(StatusCode, Json<DeliveryReceiptResponse>), ApiError> {
    if !entry.core.sends_allowed() {
        return Err(Error::Forbidden.into());
    }
    let run = parse(&run)?;
    let input: dto::FeedbackRequest =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidRequest)?;
    let reference = feedback_reference(
        input.receipt_id,
        input.report_hash,
        &input.quote,
        input.quote_ref,
    )?;
    let receipt = entry
        .core
        .sessions()
        .send_to_lead(
            actor,
            run,
            None,
            parse(input.submission_id.as_str())?,
            MessageBody::new(input.text.as_str())?,
            Some(reference),
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(reviewq_core::sessions::messages::project(receipt)?),
    ))
}

/// Resolve a private pasted passage against an exact authorized report version.
async fn resolve_quote(
    State(entry): State<Arc<ApiState>>,
    BrowserWrite(actor): BrowserWrite,
    Path((run, receipt)): Path<(String, String)>,
    ApiJson(input): ApiJson<QuoteResolveRequest>,
) -> Result<Json<Success<ResolvedQuote>>, ApiError> {
    let reference = ReportReference {
        receipt_id: parse(&receipt)?,
        sha256: parse(input.sha256.as_str())?,
    };
    let stored = entry
        .core
        .reports()
        .resolve_quote(
            actor,
            parse(&run)?,
            reference,
            MessageBody::new(input.text.as_str())?,
        )
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

async fn read_table(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<TableQuery>,
) -> Result<Json<ReportTableResponse>, ApiError> {
    let run: RunId = parse(&run)?;
    let reference = ReportReference {
        receipt_id: parse(&receipt)?,
        sha256: parse(&query.sha256)?,
    };
    let stored = entry
        .core
        .reports()
        .read_table(actor, run, reference, query.byte_offset)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}

/// A report past the reader's limits: its outline after a row, or one group's bytes.
async fn read_scan(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<ScanQuery>,
) -> Result<Response, ApiError> {
    let run: RunId = parse(&run)?;
    let reference = ReportReference {
        receipt_id: parse(&receipt)?,
        sha256: parse(&query.sha256)?,
    };
    let reports = entry.core.reports();
    Ok(match (query.after, query.from, query.to) {
        (after, None, None) => {
            let outline = reports
                .scan_outline(actor, run, reference, after.unwrap_or(0))
                .await?;
            Json(success(outline.value, outline.cursor)?).into_response()
        }
        (None, Some(from), Some(to)) => {
            let text = reports.scan_text(actor, run, reference, from..to).await?;
            Json(success(text.value, text.cursor)?).into_response()
        }
        _ => return Err(Error::InvalidRequest.into()),
    })
}

/// Version-bound browser cursors and the accepted Findings window projection.
async fn read_window(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<WindowQuery>,
) -> Result<Response, ApiError> {
    let font = client_font(&headers);
    let run: RunId = parse(&run)?;
    let report = dto::ReportReference {
        receipt_id: parse(&receipt)?,
        sha256: parse(&query.sha256)?,
    };
    let scope = format!(
        "report-window-blocks\0{run}\0{}\0{}\0{DISPLAY_INDEX_FORMAT}\0",
        report.receipt_id, report.sha256,
    );
    if let Some(table_end) = query.table_byte_end
        && !query
            .byte_offset
            .zip(query.byte_end)
            .is_some_and(|(from, to)| from < table_end && table_end <= to)
    {
        return Err(Error::InvalidRequest.into());
    }
    let core = &entry.core;
    let position = match (
        query.byte_offset,
        query.byte_end,
        query.cursor,
        query.layout,
    ) {
        (None, None, Some(token), false) => match core.decode_cursor(scope.as_bytes(), &token)? {
            WindowCursor::Before(offset) => DisplayWindowPosition::Before(offset),
            WindowCursor::After(offset) => DisplayWindowPosition::After(offset),
        },
        (offset, None, None, with_layout) => DisplayWindowPosition::AtByte {
            offset: offset.unwrap_or(0),
            with_layout,
        },
        (Some(from), Some(to), None, false) => DisplayWindowPosition::Exact { from, to },
        _ => return Err(Error::InvalidRequest.into()),
    };
    let stored = core
        .reports()
        .read_window(actor.clone(), run.clone(), report.clone(), position)
        .await?;
    let (summary, state) = stored.value;
    let result = match state {
        DisplayWindowState::Ready {
            total_blocks,
            blocks,
            previous,
            next,
            layout,
        } => {
            let token = |position| {
                PageCursor::new(&core.encode_cursor(scope.as_bytes(), &position)?)
                    .map_err(|_| Error::Internal)
            };
            let owner = |_| Owner::report(&run, report.receipt_id.as_str(), &report.sha256);
            let projected = decorate_window(
                &entry,
                &actor,
                blocks,
                &owner,
                font.as_ref(),
                None,
                query.table_byte_end,
            )
            .await?;
            dto::DisplayResult::Ready {
                total_blocks: count(u64::from(total_blocks))?,
                blocks: projected,
                previous_cursor: previous.map(WindowCursor::Before).map(token).transpose()?,
                next_cursor: next.map(WindowCursor::After).map(token).transpose()?,
                layout: layout.map(project_layout).transpose()?,
            }
        }
        DisplayWindowState::Building => dto::DisplayResult::Building,
        DisplayWindowState::Fallback(reason) => dto::DisplayResult::Fallback { reason },
    };
    let mut response = success(
        dto::ReportWindow {
            report: summary,
            index_format: count(u64::from(DISPLAY_INDEX_FORMAT))?,
            result,
        },
        stored.cursor,
    )?;
    let mut bytes = serde_json::to_vec(&response).map_err(|_| Error::Internal)?;
    if bytes.len() > MAX_WINDOW_JSON_BYTES
        && let dto::DisplayResult::Ready { blocks, .. } = &mut response.data.result
    {
        remove_tables(blocks);
        bytes = serde_json::to_vec(&response).map_err(|_| Error::Internal)?;
    }
    if bytes.len() > MAX_WINDOW_JSON_BYTES {
        return Err(Error::Internal.into());
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}
