use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::transcripts::TranscriptResultResponse;
use reviewq_protocol::ids::{RunId, SessionKey};

use super::drawing_hints::InlineDisplay;
use super::{ApiError, Entry, Path};
use crate::entry::pages::parse;

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Json<TranscriptResultResponse>, ApiError> {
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
    let result = entry
        .core
        .transcripts()
        .result(
            &entry.transcripts,
            actor.clone(),
            (run.clone(), session.clone()),
            Some(&display),
        )
        .await?;
    Ok(Json(result))
}
