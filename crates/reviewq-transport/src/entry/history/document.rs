use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_core::markdown::{
    DisplayBlockKind, MAX_WINDOW_JSON_BYTES, attach, project_block, project_table, remove_tables,
};
use reviewq_core::reports::DISPLAY_INDEX_FORMAT;
use reviewq_core::transcripts::document::{Window, WindowRead, WindowResult};
use reviewq_protocol::api::transcripts::{
    TranscriptDocument, TranscriptDocumentResult, TranscriptText,
};
use reviewq_protocol::ids::{RunId, SessionKey, TranscriptGeneration, TranscriptItemId};
use serde::Deserialize;

use super::Entry;
use crate::entry::diagrams::{self, Owner};
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{count, parse, success};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in crate::entry) struct WindowQuery {
    #[serde(rename = "ref")]
    reference: String,
    byte_offset: Option<u64>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::entry) struct MarkdownQuery {
    #[serde(rename = "ref")]
    reference: String,
    sha256: String,
}

pub(in crate::entry) async fn document(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<WindowQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let address = (parse(&run)?, parse(&session)?);
    let WindowRead {
        item,
        generation,
        window: verified,
    } = entry
        .core
        .transcripts()
        .document_window(
            &entry.transcripts,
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
    let font = diagrams::client_font(&headers);
    let drawing_owner = |byte_start| Owner::Native {
        run: run.clone(),
        session: session.clone(),
        source: query.reference.clone(),
        window: Some(diagrams::NativeWindowOwner {
            byte_start,
            sha256: hash.to_string(),
        }),
    };
    let result = match result {
        WindowResult::Ready(blocks) => {
            let mut output = Vec::with_capacity(blocks.len());
            let mut drawings_left = 8;
            let mut table_left = true;
            for block in blocks {
                let mut display = (drawings_left > 0)
                    .then(|| {
                        diagrams::observe(
                            &entry,
                            &actor,
                            drawing_owner(u64::from(block.span.byte_start)),
                            &block.markdown,
                            font.as_ref(),
                        )
                    })
                    .flatten();
                if let Some(display) = &mut display {
                    display.drawings.truncate(drawings_left);
                    drawings_left -= display.drawings.len();
                }
                if table_left
                    && block.span.kind == DisplayBlockKind::Table
                    && let Some(table) = entry.core.markdown().table(&block.markdown).await
                {
                    attach(&mut display, table);
                    table_left = false;
                }
                output.push(project_block(block, display)?);
            }
            TranscriptDocumentResult::Ready { blocks: output }
        }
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
                .then(|| {
                    diagrams::observe(&entry, &actor, drawing_owner(0), &markdown, font.as_ref())
                })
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

pub(in crate::entry) async fn markdown(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<MarkdownQuery>,
) -> Result<Response, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let address = (parse(&run)?, parse(&session)?);
    let (markdown, hash) = entry
        .core
        .transcripts()
        .document_markdown(
            &entry.transcripts,
            actor,
            address,
            &query.reference,
            &query.sha256,
        )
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
