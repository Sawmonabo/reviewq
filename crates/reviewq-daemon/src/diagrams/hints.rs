//! Which parts of a report or transcript are drawings: the hints a reply carries for the
//! drawings stored already, and whether a reader may still see a drawing's source.

use std::sync::Arc;

use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::markdown::{
    DisplayBlockKind, DisplayWindowBlock, attach, drawing_digest, mermaid_sources, project_block,
};
use reviewq_core::transcripts::ContentRequest;
use reviewq_protocol::api::reports::{DisplayBlock, DocumentDisplay};
use reviewq_protocol::ids::ReportHash;

use super::{Owner, observe_markdown};
use crate::http::ApiState;
use crate::http::reply::parse;

/// The font fingerprint the browser says it draws with, from `x-reviewq-drawing-font`.
pub(crate) fn client_font(headers: &HeaderMap) -> Option<ReportHash> {
    headers
        .get("x-reviewq-drawing-font")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The hints for the drawings of `markdown` stored already, and the rest queued to be drawn
/// when the renderer can draw in `font`.
pub(crate) fn observe(
    entry: &Arc<ApiState>,
    actor: &Actor,
    owner: Owner,
    markdown: &str,
    font: Option<&ReportHash>,
) -> Option<DocumentDisplay> {
    let prepare = entry.drawings.renderer.as_ref()?.can_draw(font);
    observe_markdown(entry, actor, owner, markdown, prepare, font)
}

/// The hints for the drawings of `markdown` stored already; nothing is queued.
pub(crate) fn known(
    entry: &Arc<ApiState>,
    actor: &Actor,
    owner: Owner,
    markdown: &str,
) -> Option<DocumentDisplay> {
    observe_markdown(entry, actor, owner, markdown, false, None)
}

/// The blocks of one report or document window, each with its drawing hints and the first
/// table the window shows. `owner_of` names the drawings' owner from a block's first byte.
/// Past `drawing_cap` drawings no block is read for drawings; with `table_end`, only a table
/// that ends by that byte is shown.
pub(crate) async fn decorate_window(
    entry: &Arc<ApiState>,
    actor: &Actor,
    blocks: Vec<DisplayWindowBlock>,
    owner_of: &impl Fn(u64) -> Owner,
    font: Option<&ReportHash>,
    drawing_cap: Option<usize>,
    table_end: Option<u64>,
) -> Result<Vec<DisplayBlock>, Error> {
    let mut output = Vec::with_capacity(blocks.len());
    let mut drawings_left = drawing_cap;
    let mut table_left = true;
    for block in blocks {
        let mut display = if drawings_left == Some(0) {
            None
        } else {
            observe(
                entry,
                actor,
                owner_of(u64::from(block.span.byte_start)),
                &block.markdown,
                font,
            )
        };
        if let (Some(display), Some(left)) = (&mut display, &mut drawings_left) {
            display.drawings.truncate(*left);
            *left -= display.drawings.len();
        }
        if table_left
            && block.span.kind == DisplayBlockKind::Table
            && table_end.is_none_or(|end| u64::from(block.span.byte_end) <= end)
            && let Some(table) = entry.core.markdown().table(&block.markdown).await
        {
            table_left = false;
            attach(&mut display, table);
        }
        output.push(project_block(block, display)?);
    }
    Ok(output)
}

/// Whether `actor` may still read the report or transcript part `owner` names, and it still
/// holds the drawing whose source digests to `hash`.
pub(crate) async fn authorized(
    entry: &ApiState,
    actor: Actor,
    owner: &Owner,
    hash: &str,
) -> Result<(), Error> {
    match owner {
        Owner::Report {
            run,
            receipt,
            report_hash,
        } => {
            let value = entry
                .core
                .reports()
                .read_version(actor, parse(run)?, Some(parse(receipt)?), false)
                .await?
                .value;
            if value
                .report
                .is_none_or(|report| report.reference.sha256.as_str() != report_hash)
            {
                return Err(Error::CursorExpired);
            }
        }
        Owner::Transcript {
            run,
            session,
            source,
            window,
        } => {
            let markdown = if let Some(window) = window {
                entry
                    .core
                    .transcripts()
                    .drawing_source(
                        actor,
                        (parse(run)?, parse(session)?),
                        source,
                        window.byte_start,
                        parse(&window.sha256)?,
                    )
                    .await?
            } else {
                let reply = entry
                    .core
                    .transcripts()
                    .content(
                        actor,
                        parse(run)?,
                        parse(session)?,
                        ContentRequest {
                            reference: source.clone(),
                            cursor: None,
                        },
                        64 * 1024,
                    )
                    .await?;
                if !reply.data.complete || reply.data.reset {
                    return Err(Error::CursorExpired);
                }
                reply.data.text.as_str().to_owned()
            };
            if !mermaid_sources(&markdown)
                .iter()
                .any(|graph| drawing_digest(graph).as_str() == hash)
            {
                return Err(Error::CursorExpired);
            }
        }
    }
    Ok(())
}
