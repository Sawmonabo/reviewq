//! Which parts of a report or transcript are drawings: the hints a reply carries for the
//! drawings stored already, and whether a reader may still see a drawing's source.

use std::sync::Arc;

use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::markdown::{drawing_digest, mermaid_sources};
use reviewq_core::transcripts::ContentRequest;
use reviewq_protocol::api::reports::DocumentDisplay;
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
