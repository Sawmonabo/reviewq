use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::transcripts::TranscriptPartPageResponse;
use reviewq_protocol::ids::{RunId, SessionKey};
use serde::Deserialize;

use super::Entry;
use super::drawing_hints::InlineDisplay;
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::parse;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    cursor: String,
}

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(request): Query<Request>,
) -> Result<Json<TranscriptPartPageResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let display = InlineDisplay {
        entry: &entry,
        actor: &actor,
        run: &run,
        session: &session,
        font: crate::entry::diagrams::client_font(&headers),
    };
    let page = entry
        .core
        .transcripts()
        .parts(
            &entry.transcripts,
            actor.clone(),
            (run.clone(), session.clone()),
            &request.cursor,
            Some(&display),
        )
        .await?;
    Ok(Json(page))
}
