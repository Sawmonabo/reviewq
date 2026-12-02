mod mutations;
mod quote;
mod table;
mod window;

pub(super) use quote::resolve as resolve_quote;
pub(super) use table::read as read_table;
pub(super) use window::read as read_window;

pub(in crate::entry) use mutations::feedback_reference;
pub(super) use mutations::{feedback, set_disposition, viewed};

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::Response;
use futures_util::stream::try_unfold;
use reviewq_core::Error;
use reviewq_core::markdown::attach;
use reviewq_core::reports::{
    self as app, ContextKey, ContextPosition, ContextRequest, FindingSelection, HistoryPosition,
    PageLimit,
};
use reviewq_protocol::api::reports as dto;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_protocol::ids::{PageCursor, ReceiptId, RunId};
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::tools::managing::FindingState;
use serde::{Deserialize, Serialize};

use crate::entry::diagrams::{self, Owner};
use crate::entry::error::{ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Summary,
    Markdown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewQuery {
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct SectionQuery {
    receipt_id: Option<String>,
    offset: Option<u64>,
    characters: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DownloadQuery {
    download: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryQuery {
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
pub(super) struct ContextQuery {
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

const PAGE_BYTES: usize = 64 * 1024;

pub(super) async fn current(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    Query(query): Query<ViewQuery>,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    view(entry, headers, parse(&run)?, None, query.view).await
}

pub(super) async fn version(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<ViewQuery>,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    view(
        entry,
        headers,
        parse(&run)?,
        Some(parse(&receipt)?),
        query.view,
    )
    .await
}

async fn view(
    entry: Arc<Entry>,
    headers: HeaderMap,
    run: RunId,
    receipt: Option<ReceiptId>,
    view: View,
) -> Result<Json<Success<dto::ReportView>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let font = diagrams::client_font(&headers);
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
        display = diagrams::observe(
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

pub(super) async fn history(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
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
    Ok(encode_page(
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

pub(super) async fn context(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    Query(query): Query<ContextQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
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
                report: app::ReportReference {
                    receipt_id: parse(&page.receipt)?,
                    hash: parse(&page.hash)?,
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
    Ok(encode_page(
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

pub(super) async fn section(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
    Query(query): Query<SectionQuery>,
) -> Result<Json<Success<dto::ReportSection>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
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

pub(super) async fn source(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    if query.download != 1 {
        return Err(Error::InvalidRequest.into());
    }
    let run: RunId = parse(&run)?;
    let receipt: ReceiptId = parse(&receipt)?;
    let stored = entry
        .core
        .reports()
        .read_version(actor.clone(), run.clone(), Some(receipt.clone()), false)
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
    let reference = app::ReportReference {
        receipt_id: receipt,
        hash: report.reference.sha256,
    };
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

fn encode_page<'a, T, K, D: Serialize>(
    items: &'a [(T, K)],
    has_more: bool,
    watermark: EventCursor,
    encode_cursor: impl Fn(&K) -> Result<PageCursor, Error>,
    project: impl Fn(Page<&'a T>) -> D,
) -> Result<Response, Error> {
    let mut length = items.len();
    loop {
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
        let body = serde_json::to_vec(&success(project(projection), watermark)?)
            .map_err(|_| Error::Internal)?;
        if body.len() <= PAGE_BYTES {
            return Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .map_err(|_| Error::Internal);
        }
        if length <= 1 {
            return Err(Error::PayloadTooLarge);
        }
        length /= 2;
    }
}

pub(in crate::entry) fn project_location(value: app::FindingLocation) -> dto::FindingLocation {
    dto::FindingLocation {
        path: value.path,
        line: value.line,
    }
}

pub(in crate::entry) fn project_basis(value: app::FindingBasis) -> dto::FindingBasis {
    dto::FindingBasis {
        kind: value.kind,
        text: value.text,
    }
}
